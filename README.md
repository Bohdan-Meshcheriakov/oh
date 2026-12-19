# oh

Answer small everyday prompts locally, in milliseconds, without a chatbot. Routing uses the Jev API for now; a local classifier can replace it later.

```
❯ oh bro what's 5 + 5 X 2
5 + 5 × 2 = 15
❯ oh picture costs 30% more than 5000$
5000 × 1.3 = 6500
❯ oh 30$/h how much per month on average
30 × 40 × 52 ÷ 12 = 5200
❯ oh volume of a box 2m by 3m by 4m
2 × 3 × 4 = 24
❯ oh will it rain tomorrow
Kyiv tomorrow, Wed 16 Dec: -4…0 °C, light snow, 28% chance (0.3 mm)
```

You always see the expression, so a wrong reading is easy to spot. The result is copied to the clipboard.

## Why

Rough numbers from an M1 MacBook, Claude Code with the hook:

| | oh | assistant |
|---|---|---|
| time to answer | ~1-2 s (routing ~1 s, local part 2 ms with a rule, ~0.6 s with the model) | usually several seconds |
| tokens sent | the prompt only, to Jev | the whole session context (system prompt, tools, files read, history): tens of thousands of tokens per request |
| cost | Jev routing call | one full model request |
| arithmetic | exact decimals | usually right, not guaranteed |

Every prompt oh answers is one assistant request less. Today that is math (with units, times and dates), unit and currency conversion, weather, facts and news; each new service takes another class of small prompts off the assistant, so the saving grows with every service added. A local router would also remove the ~1 s routing call.

## How it works

1. **Route**: [Jev](https://api.typesafe.ai) (TypeSafe's decision API) picks which local service fits the prompt, or none.
2. **Read**: the service turns messy text into a strict format. Exact rules first; otherwise a tiny model ([oh-math](https://huggingface.co/bohdan-mesh/oh-math), SmolLM2-360M fine-tuned for this, on your machine) writes it, and a grammar ([llguidance](https://github.com/guidance-ai/llguidance)) makes sure it can only produce valid output.
3. **Compute**: Rust does the actual work exactly. The model never does arithmetic.

Everything after routing runs locally: pure Rust ([candle](https://github.com/huggingface/candle)), one binary, Metal on Apple Silicon, CUDA on NVIDIA GPUs, CPU otherwise.

## Install

macOS or Linux, Homebrew:

```sh
brew install Bohdan-Meshcheriakov/tap/oh
```

macOS or Linux, no Homebrew:

```sh
curl -LsSf https://github.com/Bohdan-Meshcheriakov/oh/releases/latest/download/oh-installer.sh | sh
```

Windows:

```powershell
powershell -ExecutionPolicy Bypass -c "irm https://github.com/Bohdan-Meshcheriakov/oh/releases/latest/download/oh-installer.ps1 | iex"
```

Then:

```sh
oh login
oh doctor
```

Prebuilt binaries use Metal on Apple Silicon and the CPU everywhere else. For an NVIDIA GPU on Linux or Windows, build from source with the Rust toolchain and the CUDA toolkit (`nvcc` on `PATH`):

```sh
cargo install --git https://github.com/Bohdan-Meshcheriakov/oh oh --features cuda
```

Get a Jev API key at [console.typesafe.ai](https://console.typesafe.ai/). `oh login` stores it in the OS keychain; `oh doctor` checks the setup. The first answer that needs the model downloads it (~700MB) to `~/.cache/oh/models/`.

Using Claude Code? Add the hook from [Claude Code](#claude-code) to answer matching prompts there too.

## Use

```sh
oh what's 12 x 3
oh -p "12 x 3"
echo "7 times 6" | oh
oh -v "add 15 and 27 then double it"
oh -s math "half of 30"
oh -r "2^10"
oh services
oh config
oh logs
```

`-v` shows routing and timing, `--trace` shows which parts fired and how long each took, `-s` skips routing, `-r` prints only the result (for scripts). Exit codes: `0` answered, `3` not something oh answers, `1` error.

## Math

Exact decimal arithmetic (`0.1 + 0.2 = 0.3`, 28 digits): `+ - * / ^ ( )`, `!`, `pi`, `sqrt cbrt abs round(x, digits) floor ceil min max mod sin cos tan asin acos atan log ln exp`, angles in degrees. Understands number words, `x`/`×`, decimal commas, percentages (`30% more than 5000`, `salary 4200 minus tax 18%`), rates (`100 euro at rate 1.08`), pay over time (`25/h per month`, assuming 40h weeks and 52/12 weeks a month), splitting (`120 and 45 split between 3`), geometry.

Quantities with units are evaluated with [fend](https://github.com/printfn/fend): `22% of a month in days`, `3 weeks + 2 days in hours`, `350 km at 90 km/h how long`, `worked 8:30 to 17:15 with 45 min lunch`.

Times and dates use your time zone (from your saved location, otherwise the system's): `what time is it in tokyo`, `3pm kyiv in new york`, `time difference between london and sydney`, `days until christmas`, `what day is 1 march 2027`, `date in 90 days`. The model writes only names (`now to [Tokyo]`, `15:00 [Kyiv] to [New York]`, `@12-25 - today to days`); oh turns each into an exact moment with the OS time-zone rules (bundled on Windows) and fend does the arithmetic, so daylight saving and zone changes are always current. Answers are relative to you: `01:05 tomorrow in Tokyo (7 h ahead of you)`.

## Weather

Now, today, tonight, tomorrow, a weekday, the weekend or the week ahead, at your location or a named city (`will it rain tomorrow`, `weather in Lviv this weekend`, `kyiv weather`). Answers are short: temperatures, sky, chance and amount of rain or snow, strong wind.

Your location is set on the first run or with `oh config`, or asked on your first weather question. oh finds the city in the [GeoNames](https://www.geonames.org/) list of cities over 15,000 people (any spelling or language: `Kyiv`, `Kiev`, `Київ`; add a region or country to narrow it: `paris texas`), ranks the matches with Jev and asks you only when it is unsure. An empty location saves none; weather still works for named places.

Forecasts come from [Open-Meteo](https://open-meteo.com/) (no key) and are kept 12 hours per place (`OH_WEATHER_TTL_H`), so most answers are instant; an older forecast is still used while a fresh one downloads in the background. Units are °F/mph/inch when your saved location is in the US, otherwise °C/km/h/mm.

## Facts

Short encyclopedia facts about well-known people, places, things and events (`capital of australia`, `who was ada lovelace`, `when was the eiffel tower built`, `who is the ceo of nvidia`). oh never writes a fact itself: it finds the article and quotes it, with the source.

- Exact fields (capital, population, currency, leaders, official language, birth and death, founding, author, dates, location) come from [Wikidata](https://www.wikidata.org/); everything else is the matching sentence from the start of the [Wikipedia](https://en.wikipedia.org/) article.
- Answers come from a local index of ~200k articles: countries, capitals, elements, landmarks, leaders and other reference topics, plus the articles read most steadily over the last 12 months (trends and news are left out). It downloads once on the first facts question (~70 MB, `oh facts` shows it) and is built into `~/.cache/oh/facts/` in a few seconds; until then answers come from the Wikipedia API.
- Not in the index: oh asks the Wikipedia and Wikidata APIs (~2 s), and keeps the answer 30 days.
- Ambiguous names (`dracula`, `georgia`, `mercury`): the plain Wikipedia title wins (the novel, not the films); when several articles share the name, Jev picks the one the question means from their first sentences, while it routes the question.
- Abbreviations (`IPTC`, `nato`): when the topic is one short word, Jev also judges whether it is an abbreviation, alongside routing. If it is, only an exact title counts (no typo matching, no Wikipedia "did you mean"), so `ITPC` never turns into `ITC`; with no exact match, your fallback AI answers. Other words get typo matching (`einstien`, `beatels`), but only after the Wikipedia API finds nothing.

Text from Wikipedia is [CC BY-SA 4.0](https://creativecommons.org/licenses/by-sa/4.0/), Wikidata is CC0.

## News

`news` (or `world news`, `local news`, `headlines`) gives one page: your city, the world and every topic you follow, in your news language, with source and age. `latest on openai` or `news about bitcoin` gives one topic.

- Set in `oh config`: `news_language` (your country's languages are suggested, any of the ~40 Google News editions works) and `topics`, in your own words, several per line allowed (`"EU, Japan, AI and chess"`). Delete a line to stop following it.
- New topics are split into topics and places by your fallback AI, or, with the private local model, matched locally against a built-in list of ~1,360 news topics and places: [IPTC Media Topics](https://iptc.org/standards/media-topics/), every country, regions (EU, Middle East, Balkans…) and common tech and sports topics, with names in all news languages from [Wikidata](https://www.wikidata.org/). When a word fits several entries, Jev picks, and asks you when it is unsure. Words that fit nothing are kept as you typed them.
- Business, Technology, Science, Health, Sports and Entertainment come from Google News' own sections of your edition; other topics and places are a search in your language and in English (`"Європейський Союз" OR "European Union"`).
- Summaries: every 4 hours the background refresh sends the page's stories, each with the headlines several outlets gave it, to your fallback AI agent in one call, and keeps one or two sentences per story written only from those headlines, with links to up to two outlets (clickable in terminals that support links). Non-news (listings, tracker pages) is dropped. Without an agent, or when summaries are older than 6 hours, the page shows headlines.
- Fresh only: while it runs, the background process re-fetches every section before it is 2 hours old (`OH_NEWS_TTL_MIN`) and deletes older ones; a page asked after a longer pause is fetched again (~1-2 s), never shown stale. Headlines older than a day are left out.
- Sources: [Google News](https://news.google.com/) RSS; [Wikipedia "In the news"](https://en.wikipedia.org/wiki/Portal:Current_events) and [GDELT](https://www.gdeltproject.org/) when Google fails, in English. `OH_NEWS_LANG` overrides the language (`en`, `uk`, …).

## Conversions

Units and currencies, the categories of the iPhone calculator's converter: length, area, volume and cooking measures, weight, temperature, speed, time, data, energy, power, pressure, force, angle, fuel economy and currency (`5 miles to km`, `72°F in c`, `how many cups in 2 liters`, `5'10" in cm`, `100 usd to eur`, `$50 in yen`, `1000 гривень в доларах`). With no target, units go to the other system (miles → km, °C → °F) and money to your home currency.

- The ~140 units with their names and abbreviations are a local table (`engine/data/units.tsv`); answers need no network.
- Currencies: 185 ISO codes with names in all news languages and symbols from Wikidata (`engine/data/currencies.tsv`, rebuilt with `cargo run -p oh-engine --example build_data -- currencies`). `$`, "dollars" or "pounds" mean your home currency when it is one of them, otherwise the usual one (USD, GBP).
- Exchange rates are kept in `~/.cache/oh/rates.json`: the background process refreshes them every 6 hours from [ExchangeRate-API](https://www.exchangerate-api.com) (daily rates, no key), with the [European Central Bank](https://www.ecb.europa.eu/stats/policy_and_exchange_rates/euro_reference_exchange_rates/html/index.en.html) as a fallback. Answers say the rates' date; rates older than a day are fetched again first (`OH_RATES_URL` overrides the source).

## Background refresh

`background = true` in `oh config` (on by default from the first run) installs a job that runs `oh refresh` every hour, even when you don't use oh: launchd on macOS (`~/Library/LaunchAgents/dev.oh.refresh.plist`), a systemd user timer on Linux (`~/.config/systemd/user/oh-refresh.timer`, cron without systemd), Task Scheduler on Windows. Each run does only what is due: exchange rates older than 6 hours, the forecast for your location, news summaries every 4 hours. Runs missed while the computer slept happen on wake (on Linux systemd timers run while you are logged in). The job keeps your PATH so it finds your AI agent, and repairs itself when oh moves. `oh refresh` runs it by hand, `oh doctor` shows the last run, the log is `~/.cache/oh/refresh.log`. `background = false` removes the job.

## When oh can't answer

`fallback` in `oh config` names the AI agent oh hands questions to when no service fits; the file lists the ones found on your computer (Claude Code, Codex, Gemini CLI, Ollama, opencode), and oh checks that the chosen one works. oh then hands such questions to it with the smallest, fastest model and a "one or two sentences" instruction. The last option, also used when no agent is found, is oh's private local model (SmolLM2-360M-Instruct): less capable and answering from memory rather than sources, but nothing leaves your computer. The saved command is in the `[saved.fallback]` part of `~/.config/oh/config.toml` (`{prompt}` is the question), so any other CLI works too. Scripts use it only once a choice is saved; the Claude Code hook never does (Claude answers there).

## Claude Code

Answer matching prompts before they reach Claude. In `~/.claude/settings.json`:

```json
{
  "hooks": {
    "UserPromptSubmit": [
      { "hooks": [{ "type": "command", "command": "oh hook", "timeout": 8 }] }
    ]
  }
}
```

Matched prompt: Claude Code shows the answer as a blocked prompt (`80 × 15 ÷ 100 = 12`), the result is copied to the clipboard and nothing goes to Claude. Anything else, or any error: the prompt goes to Claude as usual. Prompts over 200 characters, slash commands and prompts starting with `!!` are never intercepted.

## Wrong answer? `oh no`

```
❯ oh no
✓ Marked as wrong: "picture costs 30% more than 5000" → 5000 × 0.75 = 3750
❯ oh no 5000 x 1.3
```

Marks the last answer as wrong, optionally with the right expression, number or a note. Every call and correction is kept in `~/.local/share/oh/history.jsonl` on your machine (`OH_NO_HISTORY=1` turns it off).

## Privacy and `oh share`

oh sends your prompt to Jev for routing. Weather sends only coordinates of a city (to Open-Meteo), never your prompt; facts send only the topic (`Eiffel Tower`) to Wikipedia and Wikidata, and only when it is not in the local index; news sends your city name or the topic (`openai`) to Google News; the city list is downloaded once from GeoNames, and your saved city is ranked by Jev when you set it. Your history never leaves your machine unless you run `oh share`:

- it shows exactly what would be sent: the prompts you marked with `oh no`, what oh answered and your corrections, with emails, links, phone numbers and key-like strings removed
- it says where it goes and what for: training better oh models
- nothing is sent until you type `yes`
- each example is sent at most once
- by default it offers prompts oh routed to a service (answered right or wrong) and anything you marked with `oh no`, each with Jev's routing decision (the service it picked, its confidence for each service, and the service list it chose from)
- `oh share --all` offers every prompt not shared yet, also the ones oh passed on (like prompts typed in Claude Code): data for a future local router
- `--dry-run` only shows what that mode would send: `oh share --dry-run`, `oh share --all --dry-run`

## Config

| var                                                          | default                      |                                                           |
| ------------------------------------------------------------ | ---------------------------- | --------------------------------------------------------- |
| `JEV_API_KEY`                                                |                              | prefer `oh login` (keychain)                              |
| `JEV_BASE_URL`                                               | `https://api.typesafe.ai/v1` |                                                           |
| `JEV_MODEL`                                                  | `jev-latest`                 |                                                           |
| `JEV_TIMEOUT_S`                                              | `20`                         | interactive; the hook always uses 3s                      |
| `OH_MIN_PROB`                                                | `0.8`                        | how sure Jev must be to answer                            |
| `OH_ADDR`                                                    | `127.0.0.1:7410`             | local service daemon                                      |
| `OH_MAX_LOADED`                                              | `3`                          | models kept in memory                                     |
| `OH_IDLE_MIN`                                                | `15`                         | daemon exits after idle minutes (`0` = never)             |
| `OH_SERVICES`                                                |                              | custom `services.toml`                                    |
| `OH_SHARE_URL`                                               |                              | where `oh share` sends                                    |
| `OH_WEATHER_TTL_H`                                           | `12`                         | hours a downloaded forecast counts as fresh               |
| `OH_FACTS_URL`                                               | Hugging Face `oh-facts`      | where the facts index data downloads from (or `file://`)  |
| `OH_FACTS_REST`                                              | `1`                          | `0`: facts only from the local index, no API calls        |
| `OH_NEWS_TTL_MIN`                                            | `120`                        | minutes headlines count as fresh                          |
| `OH_NEWS_LANG`                                               | `local`                      | language of local news (`en`, `de`, …)                    |
| `OH_NO_COPY`, `OH_NO_ANIM`, `OH_NO_KEYRING`, `OH_NO_HISTORY` |                              | turn off clipboard, download animation, keychain, history |

Settings can also live in `~/.config/oh/.env` (see `.env.example`). Key lookup order: `JEV_API_KEY`, keychain, env file. On macOS the key goes through `/usr/bin/security`, so upgrades never trigger Keychain prompts.

`oh config` opens your settings in `$VISUAL`/`$EDITOR` (else nano or vi) as `~/.config/oh/config.toml`, each field with an example above it; save and close to apply. On the first run oh opens it filled with what it detected. When you save, your fallback AI agent checks what you changed: it fixes typos (`ukranian`, `springfeild`, `claud`), splits and names your topics, and when a value could mean clearly different things (which Springfield, which Mercury) oh asks you to pick, with a single keypress or your own text. Every value is then checked by oh itself (city list, news languages, agents found); what still fails is listed at the top and the editor reopens. With the private local model, or if the agent fails, oh checks the file without it. What oh worked out from your values (the city's coordinates and time zone, topic IDs and search queries, the agent's command) is kept at the bottom of the same file, under `[saved]`; settings from older versions are moved there on first run. City list and forecasts: `~/.cache/oh/geo/`, `~/.cache/oh/weather/`.

Logs: `~/.cache/oh/oh.log` (`oh logs`), daemon output `~/.cache/oh/serve.log`.

## Services

A service is a `[[service]]` block in `services.toml`: a Rust handler alone (like `weather`, rules only), or a Hugging Face model (`org/name@revision`, revision = branch, tag or commit, default `main`; oh checks which commit it points to on every model load and downloads only files that changed when it moved, then deletes versions no longer used; offline it keeps the cached copy), a system prompt, a few examples, an output constraint (regex, Lark grammar or JSON schema) and an optional Rust handler (`engine/src/handlers/`). Copy the file to `~/.config/oh/services.toml` to add your own. Llama-architecture models with a ChatML template (SmolLM2, Llama) for now.

`oh eval` checks routing on `router/eval/cases.tsv` (`prompt<TAB>service|none`): accuracy, confusions, consistency and a suggested `OH_MIN_PROB`.

## Server

`server/` is oh's web service (`oh-server`), today only the receiving end of `oh share`: `POST /v1/share` checks the payload (`share/`, shared with the CLI), redacts it again, and stores one JSON object per share in a GCS bucket (`OH_SHARE_BUCKET`, credentials from the GCE metadata server) or a local folder (`OH_SHARE_DIR`). No IP address is stored; the country comes from Cloudflare's `CF-IPCountry`. `OH_SHARE_PER_HOUR` (default 30) limits shares per address. `GET /healthz` for probes.

```sh
OH_SHARE_DIR=/tmp/shares cargo run -p oh-server
OH_SHARE_URL=http://localhost:8080/v1/share oh share
```

`.github/workflows/server.yml` builds `server/Dockerfile` on pushes to `main` that touch it and pushes the image to the registry in the repository variables `OH_SERVER_IMAGE`, `GCP_WIF_PROVIDER`, `GCP_SERVICE_ACCOUNT` (keyless, workload identity).

## Develop

```sh
just test
just install
```

Release: bump `version` in `Cargo.toml`, commit, then `git tag v0.x.y && git push --tags`. The `Release` workflow builds macOS, Linux and Windows binaries, publishes a GitHub release with installers and updates the Homebrew formula in `Bohdan-Meshcheriakov/homebrew-tap`.

`oh serve` runs the daemon in the foreground: `curl -s localhost:7410/s/math -H 'content-type: application/json' -d '{"text":"half of 30"}'`.

## License

Apache-2.0. City data: [GeoNames](https://www.geonames.org/) (CC BY 4.0). Weather data: [Open-Meteo](https://open-meteo.com/) (CC BY 4.0). News topics: [IPTC Media Topics](https://iptc.org/standards/media-topics/) (CC BY 4.0) and [Wikidata](https://www.wikidata.org/) (CC0); rebuilt with `cargo run -p oh-engine --example build_data -- topics`. Exchange rates: [Rates By Exchange Rate API](https://www.exchangerate-api.com) and the ECB.
