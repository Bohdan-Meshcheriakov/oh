FROM rust:1-bookworm AS build
WORKDIR /src
COPY . .
RUN cargo build --release --locked -p oh-server

FROM gcr.io/distroless/cc-debian12:nonroot
COPY --from=build /src/target/release/oh-server /oh-server
EXPOSE 8080
ENTRYPOINT ["/oh-server"]
