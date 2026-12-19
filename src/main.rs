//! naxus-lsp — `.nx` 用 Language Server。

mod analyze;
mod server;

pub const VERSION: &str = match option_env!("NAXUS_SDK_VERSION") {
    Some(s) => s,
    None => env!("CARGO_PKG_VERSION"),
};

#[tokio::main]
async fn main() {
    if std::env::args().nth(1).as_deref() == Some("--version") {
        println!("naxus-lsp {VERSION}");
        return;
    }
    server::run().await;
}
