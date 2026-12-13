features := if os() == "macos" { if arch() == "aarch64" { "--features metal" } else { "" } } else if shell("command -v nvcc || true") != "" { "--features cuda" } else { "" }

install:
    cargo install --path router {{features}}

test:
    cargo test

eval runs="3":
    oh eval --runs {{runs}}
