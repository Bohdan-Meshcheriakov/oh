use crate::config::{Constraint, cache_dir};
use anyhow::{Context, Result, anyhow, bail};
use candle_core::{DType, Device, Tensor};
use candle_nn::VarBuilder;
use candle_transformers::models::llama::{Cache, Config as LlamaCfg, Llama, LlamaConfig};
use llguidance::api::TopLevelGrammar;
use llguidance::{Matcher, ParserFactory};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use tokenizers::Tokenizer;
use toktrie_hf_tokenizers::ByteTokenizer;

const FILES: [&str; 3] = ["config.json", "tokenizer.json", "model.safetensors"];
const EOS_TOKEN: &str = "<|im_end|>";
const DOWNLOAD_ATTEMPTS: usize = 3;

pub struct Model {
    llama: Llama,
    cfg: LlamaCfg,
    device: Device,
    dtype: DType,
    tokenizer: Tokenizer,
    factory: ParserFactory,
    eos: u32,
    prefixes: std::sync::Mutex<std::collections::HashMap<String, (Cache, usize)>>,
}

impl Model {
    pub fn load(id: &str, progress: &dyn Fn(String)) -> Result<Self> {
        let dir = resolve(id, progress)?;
        match Self::load_dir(&dir) {
            Ok(m) => Ok(m),
            Err(e) if !Path::new(id).is_dir() => {
                eprintln!("oh: cached model {id} looks broken ({e:#}), downloading again");
                std::fs::remove_dir_all(&dir).ok();
                if let Some(root) = dir.parent() {
                    std::fs::remove_dir_all(root.join("blobs")).ok();
                }
                let dir = resolve(id, progress)?;
                Self::load_dir(&dir).context("model files are broken even after a fresh download")
            }
            Err(e) => Err(e),
        }
    }

    fn load_dir(dir: &Path) -> Result<Self> {
        let device = device();
        let dtype = if device.is_cpu() { DType::F32 } else { DType::F16 };
        let cfg = llama_config(&std::fs::read(dir.join("config.json"))?)?;
        let vb = unsafe { VarBuilder::from_mmaped_safetensors(&[dir.join("model.safetensors")], dtype, &device)? };
        let llama = Llama::load(vb, &cfg)?;
        let tokenizer = Tokenizer::from_file(dir.join("tokenizer.json")).map_err(|e| anyhow!("tokenizer: {e}"))?;
        let eos = tokenizer
            .token_to_id(EOS_TOKEN)
            .ok_or_else(|| anyhow!("tokenizer has no {EOS_TOKEN} token"))?;
        let mut bt = ByteTokenizer::from_file(dir.join("tokenizer.json"))?;
        bt.set_eos_token(eos);
        let tok_env = bt.into_tok_env(Some(cfg.vocab_size))?;
        let mut factory = ParserFactory::new_simple(&tok_env)?;
        factory.quiet();
        Ok(Self { llama, cfg, device, dtype, tokenizer, factory, eos, prefixes: Default::default() })
    }

    fn encode(&self, text: &str) -> Result<Vec<u32>> {
        Ok(self.tokenizer.encode(text, false).map_err(|e| anyhow!("encode: {e}"))?.get_ids().to_vec())
    }

    pub fn prefix_cache(&self, prefix: &str) -> Result<(Cache, usize)> {
        let mut map = self.prefixes.lock().unwrap_or_else(|e| e.into_inner());
        if let Some((c, n)) = map.get(prefix) {
            return Ok((c.clone(), *n));
        }
        let mut cache = Cache::new(true, self.dtype, &self.cfg, &self.device)?;
        let toks = self.encode(prefix)?;
        if !toks.is_empty() {
            let input = Tensor::new(toks.as_slice(), &self.device)?.unsqueeze(0)?;
            self.llama.forward(&input, 0, &mut cache)?;
        }
        if map.len() >= 8 {
            map.clear();
        }
        map.insert(prefix.to_string(), (cache.clone(), toks.len()));
        Ok((cache, toks.len()))
    }

    pub fn generate(&self, prompt: &Prompt, constraint: Option<&Constraint>, max_tokens: usize) -> Result<String> {
        let mut matcher = constraint
            .map(|c| -> Result<Matcher> { Ok(Matcher::new(self.factory.create_parser(grammar(c)))) })
            .transpose()?;
        let (mut cache, mut pos) = self.prefix_cache(&prompt.prefix)?;
        let mut pending: Vec<u32> = self.encode(&prompt.suffix)?;
        let mut out: Vec<u32> = Vec::new();
        let mut done = false;
        while out.len() < max_tokens {
            if let Some(m) = matcher.as_mut() {
                let ff = m.consume_ff_tokens();
                if !ff.is_empty() {
                    out.extend(&ff);
                    pending.extend(&ff);
                }
                if m.is_stopped() {
                    done = true;
                    break;
                }
            }
            let input = Tensor::new(pending.as_slice(), &self.device)?.unsqueeze(0)?;
            let logits: Vec<f32> = self.llama.forward(&input, pos, &mut cache)?.squeeze(0)?.to_vec1()?;
            pos += pending.len();
            pending.clear();
            let mask = match matcher.as_mut() {
                Some(m) => Some(m.compute_mask()?),
                None => None,
            };
            let tok = logits
                .iter()
                .enumerate()
                .filter(|(i, _)| mask.as_ref().is_none_or(|m| m.is_allowed(*i as u32)))
                .max_by(|a, b| a.1.total_cmp(b.1))
                .map(|(i, _)| i as u32)
                .ok_or_else(|| anyhow!("constraint allows no token"))?;
            if tok == self.eos {
                done = true;
                break;
            }
            if let Some(m) = matcher.as_mut() {
                m.consume_token(tok)?;
            }
            out.push(tok);
            pending.push(tok);
        }
        if let Some(m) = matcher.as_mut() {
            if let Some(e) = m.get_error() {
                bail!("constraint: {e}");
            }
            if !done && !m.is_accepting()? {
                bail!("output did not complete within {max_tokens} tokens");
            }
        }
        self.tokenizer.decode(&out, true).map_err(|e| anyhow!("decode: {e}"))
    }
}

fn grammar(c: &Constraint) -> TopLevelGrammar {
    match c {
        Constraint::Regex(rx) => TopLevelGrammar::from_regex(rx),
        Constraint::Lark(g) => TopLevelGrammar::from_lark(g.clone()),
        Constraint::JsonSchema(v) => TopLevelGrammar::from_json_schema(v.clone()),
    }
}

fn llama_config(json: &[u8]) -> Result<LlamaCfg> {
    let mut value: serde_json::Value = serde_json::from_slice(json)
        .context("config.json: only llama-architecture models are supported for now")?;
    if let Some(theta) = value.pointer("/rope_parameters/rope_theta").cloned() {
        value["rope_theta"] = theta;
    }
    let raw: LlamaConfig = serde_json::from_value(value)
        .context("config.json: only llama-architecture models are supported for now")?;
    Ok(raw.into_config(false))
}

#[cfg(test)]
mod config_tests {
    use super::llama_config;

    #[test]
    fn rope_theta_from_rope_parameters() {
        let json = br#"{"hidden_size":960,"intermediate_size":2560,"num_hidden_layers":32,"num_attention_heads":15,
            "num_key_value_heads":5,"rms_norm_eps":1e-5,"vocab_size":49152,"max_position_embeddings":8192,
            "rope_parameters":{"rope_theta":100000,"rope_type":"default"}}"#;
        assert_eq!(llama_config(json).unwrap().rope_theta, 100000.0);
    }

    #[test]
    fn rope_theta_top_level_still_works() {
        let json = br#"{"hidden_size":960,"intermediate_size":2560,"num_hidden_layers":32,"num_attention_heads":15,
            "num_key_value_heads":5,"rms_norm_eps":1e-5,"vocab_size":49152,"max_position_embeddings":8192,
            "rope_theta":500000}"#;
        assert_eq!(llama_config(json).unwrap().rope_theta, 500000.0);
    }
}

fn device() -> Device {
    #[cfg(any(feature = "metal", all(target_os = "macos", target_arch = "aarch64")))]
    if let Ok(d) = Device::new_metal(0) {
        return d;
    }
    #[cfg(feature = "cuda")]
    if let Ok(d) = Device::new_cuda(0) {
        return d;
    }
    Device::Cpu
}

pub fn fetch(id: &str, progress: &dyn Fn(String)) -> Result<()> {
    resolve(id, progress).map(|_| ())
}

pub fn cached_bytes(id: &str) -> Option<u64> {
    let local = Path::new(id);
    let dir = if local.is_dir() {
        local.to_path_buf()
    } else {
        let (repo, rev) = split(id);
        cached_commit(repo, rev)?
    };
    FILES
        .iter()
        .map(|f| std::fs::metadata(dir.join(f)).ok().map(|m| m.len()))
        .sum::<Option<u64>>()
}

pub fn split(id: &str) -> (&str, &str) {
    match id.rsplit_once('@') {
        Some((repo, rev)) if !repo.is_empty() && !rev.is_empty() => (repo, rev),
        _ => (id, "main"),
    }
}

fn repo_dir(repo: &str) -> PathBuf {
    cache_dir().join("models").join(repo.replace('/', "--"))
}

fn ref_file(repo: &str, rev: &str) -> PathBuf {
    repo_dir(repo).join("refs").join(rev.replace('/', "--"))
}

fn complete(dir: &Path) -> bool {
    FILES.iter().all(|f| dir.join(f).exists())
}

fn cached_commit(repo: &str, rev: &str) -> Option<PathBuf> {
    let sha = std::fs::read_to_string(ref_file(repo, rev)).ok()?;
    let dir = repo_dir(repo).join(sha.trim());
    complete(&dir).then_some(dir)
}

struct Remote {
    sha: String,
    blobs: std::collections::HashMap<String, String>,
}

fn remote_commit(repo: &str, rev: &str) -> Result<Remote> {
    let url = format!("https://huggingface.co/api/models/{repo}/revision/{rev}?blobs=true");
    let mut req = ureq::get(&url).config().timeout_global(Some(std::time::Duration::from_secs(10))).build();
    if let Ok(t) = std::env::var("HF_TOKEN") {
        req = req.header("Authorization", &format!("Bearer {t}"));
    }
    let body = req.call()?.into_body().read_to_string()?;
    let v: serde_json::Value = serde_json::from_str(&body).with_context(|| format!("parse {url}"))?;
    let sha = v["sha"].as_str().map(str::to_string).ok_or_else(|| anyhow!("no commit in {url}"))?;
    let blobs = v["siblings"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|f| {
            let name = f["rfilename"].as_str()?;
            let key = f["lfs"]["sha256"].as_str().or_else(|| f["blobId"].as_str())?;
            Some((name.to_string(), key.to_string()))
        })
        .collect();
    Ok(Remote { sha, blobs })
}

fn hint(e: &anyhow::Error) -> &'static str {
    match fatal_status(e) {
        Some(401 | 403 | 404) => {
            "not found on Hugging Face, or private/gated (check the model name and @revision in services.toml, set HF_TOKEN for private models)"
        }
        Some(_) => "rejected by Hugging Face",
        None => "offline? private model needs HF_TOKEN; or set model to a local dir",
    }
}

const MANIFEST: &str = ".blobs";

fn prune(repo: &str) {
    let root = repo_dir(repo);
    let keep: Vec<String> = std::fs::read_dir(root.join("refs"))
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|e| std::fs::read_to_string(e.path()).ok().map(|s| s.trim().to_string()))
        .collect();
    let mut used = std::collections::HashSet::new();
    for e in std::fs::read_dir(&root).into_iter().flatten().flatten() {
        let name = e.file_name().to_string_lossy().to_string();
        if name == "refs" || name == "blobs" {
            continue;
        }
        let p = e.path();
        if keep.contains(&name) {
            let manifest = std::fs::read_to_string(p.join(MANIFEST)).unwrap_or_default();
            used.extend(manifest.lines().filter_map(|l| l.split_once(' ')).map(|(_, k)| k.to_string()));
            continue;
        }
        if p.is_dir() { std::fs::remove_dir_all(&p).ok() } else { std::fs::remove_file(&p).ok() };
    }
    for e in std::fs::read_dir(root.join("blobs")).into_iter().flatten().flatten() {
        if !used.contains(&*e.file_name().to_string_lossy()) {
            std::fs::remove_file(e.path()).ok();
        }
    }
}

fn link(blob: &Path, dst: &Path) -> Result<()> {
    std::fs::remove_file(dst).ok();
    if std::fs::hard_link(blob, dst).is_err() {
        std::fs::copy(blob, dst).with_context(|| format!("copy {} to {}", blob.display(), dst.display()))?;
    }
    Ok(())
}

fn resolve(id: &str, progress: &dyn Fn(String)) -> Result<PathBuf> {
    let local = Path::new(id);
    if local.is_dir() {
        return Ok(local.to_path_buf());
    }
    let (repo, rev) = split(id);
    let remote = match remote_commit(repo, rev) {
        Ok(r) => r,
        Err(e) => {
            if let Some(dir) = cached_commit(repo, rev) {
                eprintln!("oh: could not check {id} for updates ({e:#}), using the cached copy");
                return Ok(dir);
            }
            let h = hint(&e);
            return Err(e.context(format!("{id}: {h}")));
        }
    };
    let sha = remote.sha;
    let dir = repo_dir(repo).join(&sha);
    let blobs = repo_dir(repo).join("blobs");
    std::fs::create_dir_all(&dir)?;
    std::fs::create_dir_all(&blobs)?;
    let mut manifest = String::new();
    for f in FILES {
        let key = remote.blobs.get(f).cloned().ok_or_else(|| anyhow!("{id}: {f} missing in the repo at {sha}"))?;
        manifest.push_str(&format!("{f} {key}\n"));
        let dst = dir.join(f);
        let blob = blobs.join(&key);
        if dst.exists() && blob.exists() {
            continue;
        }
        if blob.exists() {
            link(&blob, &dst)?;
            continue;
        }
        let url = format!("https://huggingface.co/{repo}/resolve/{sha}/{f}");
        let mut last = None;
        for attempt in 1..=DOWNLOAD_ATTEMPTS {
            match download(&url, &blob, &|pct| progress(format!("downloading {f} {pct}%"))) {
                Ok(()) => {
                    last = None;
                    break;
                }
                Err(e) if fatal_status(&e).is_some() => {
                    let h = hint(&e);
                    return Err(e.context(format!("{id}/{f}: {h}")));
                }
                Err(e) => {
                    eprintln!("oh: download {url} attempt {attempt}/{DOWNLOAD_ATTEMPTS} failed: {e:#}");
                    progress(format!("download failed, retry {attempt}/{DOWNLOAD_ATTEMPTS}"));
                    last = Some(e);
                    std::thread::sleep(std::time::Duration::from_secs(2u64.pow(attempt as u32)));
                }
            }
        }
        if let Some(e) = last {
            let h = hint(&e);
            return Err(e.context(format!("could not download {id}/{f} ({h})")));
        }
        link(&blob, &dst)?;
    }
    std::fs::write(dir.join(MANIFEST), manifest)?;
    let rf = ref_file(repo, rev);
    std::fs::create_dir_all(rf.parent().unwrap_or(&dir))?;
    std::fs::write(&rf, &sha)?;
    prune(repo);
    Ok(dir)
}

fn fatal_status(e: &anyhow::Error) -> Option<u16> {
    match e.downcast_ref::<ureq::Error>() {
        Some(ureq::Error::StatusCode(c)) if (400..500).contains(c) && *c != 408 && *c != 429 => Some(*c),
        _ => None,
    }
}

fn download(url: &str, dst: &Path, progress: &dyn Fn(u64)) -> Result<()> {
    eprintln!("oh: downloading {url}");
    let mut req = ureq::get(url);
    if let Ok(t) = std::env::var("HF_TOKEN") {
        req = req.header("Authorization", &format!("Bearer {t}"));
    }
    let resp = req.call()?;
    let total = resp
        .headers()
        .get("content-length")
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.parse::<u64>().ok());
    let tmp = dst.with_extension("part");
    let mut file = std::fs::File::create(&tmp)?;
    let mut reader = resp.into_body().into_reader();
    let mut buf = vec![0u8; 1 << 16];
    let mut got: u64 = 0;
    let mut last_pct = u64::MAX;
    loop {
        let n = reader.read(&mut buf)?;
        if n == 0 {
            break;
        }
        file.write_all(&buf[..n])?;
        got += n as u64;
        if let Some(t) = total.filter(|t| *t > 0) {
            let pct = got * 100 / t;
            if pct != last_pct {
                progress(pct);
                last_pct = pct;
            }
        }
    }
    file.flush()?;
    drop(file);
    if let Some(t) = total
        && got != t
    {
        std::fs::remove_file(&tmp).ok();
        bail!("incomplete download: got {got} of {t} bytes");
    }
    std::fs::rename(&tmp, dst)?;
    Ok(())
}

pub struct Prompt {
    pub prefix: String,
    pub suffix: String,
}

pub fn chatml(system: Option<&str>, examples: &[(String, String)], text: &str) -> Prompt {
    let mut prefix = String::new();
    if let Some(s) = system {
        prefix.push_str(&format!("<|im_start|>system\n{s}<|im_end|>\n"));
    }
    for (q, a) in examples {
        prefix.push_str(&format!("<|im_start|>user\n{q}<|im_end|>\n<|im_start|>assistant\n{a}<|im_end|>\n"));
    }
    Prompt { prefix, suffix: format!("<|im_start|>user\n{text}<|im_end|>\n<|im_start|>assistant\n") }
}

#[cfg(test)]
mod tests {
    use super::split;

    #[test]
    fn split_revision() {
        assert_eq!(split("bohdan-mesh/oh-math@stable"), ("bohdan-mesh/oh-math", "stable"));
        assert_eq!(split("bohdan-mesh/oh-math"), ("bohdan-mesh/oh-math", "main"));
        assert_eq!(split("org/m@537c472e"), ("org/m", "537c472e"));
        assert_eq!(split("org/m@"), ("org/m@", "main"));
    }
}
