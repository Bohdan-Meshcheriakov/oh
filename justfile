install:
    cargo install --path router --features metal

test:
    cargo test

eval runs="3":
    oh eval --runs {{runs}}
