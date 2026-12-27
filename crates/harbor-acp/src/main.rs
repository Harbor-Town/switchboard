//! harbor-acp: `harbor acp` as a program of its own, for an editor set up with it. See the library.

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.first().is_some_and(|a| a == "--version") {
        println!("harbor-acp {}", env!("CARGO_PKG_VERSION"));
        return Ok(());
    }
    harbor_acp::serve(|| harbor_acp::settings(&args)).await
}
