//! naxus-lsp — `.nx` 用 Language Server（診断 MVP）。

mod analyze;
mod server;

#[tokio::main]
async fn main() {
    server::run().await;
}