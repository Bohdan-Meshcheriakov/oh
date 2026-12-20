features := if shell("command -v nvcc || true") != "" { "--features cuda" } else { "" }

[private]
default:
    @just --list

install:
    cargo install --path router {{features}}

test:
    cargo test

eval runs="3":
    oh eval --runs {{runs}}
