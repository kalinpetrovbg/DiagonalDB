# DiagonalDB MCP server.
#   docker build -t diagonaldb-mcp .
#   claude mcp add diagonaldb -- docker run -i --rm -v diagonaldb-data:/data diagonaldb-mcp
FROM rust:1-slim AS build
WORKDIR /src
COPY . .
RUN cargo build --release -p diagonal-mcp

FROM debian:stable-slim
COPY --from=build /src/target/release/diagonaldb-mcp /usr/local/bin/diagonaldb-mcp
VOLUME /data
ENTRYPOINT ["diagonaldb-mcp", "--data", "/data"]