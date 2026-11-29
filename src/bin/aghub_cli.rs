//! `aghub` binary: thin wrapper around `aghub::cli::run`. The multi-threaded
//! runtime keeps hub calls flowing while the MCP stdio loop blocks on stdin.

#[tokio::main(flavor = "multi_thread")]
async fn main() {
    let code = aghub::cli::run(std::env::args().skip(1).collect()).await;
    std::process::exit(code);
}
