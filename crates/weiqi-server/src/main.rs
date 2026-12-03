//! `weiqi-server` 可执行入口。

use std::io;

use tokio::net::TcpListener;
use tracing_subscriber::EnvFilter;
use weiqi_protocol::PROTOCOL_VERSION;

#[tokio::main]
async fn main() -> io::Result<()> {
    let filter = EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info"));
    tracing_subscriber::fmt().with_env_filter(filter).init();

    let cli_bind = weiqi_server::bind_from_args(std::env::args().skip(1))
        .map_err(|message| io::Error::new(io::ErrorKind::InvalidInput, message))?;
    let bind = weiqi_server::resolve_bind(cli_bind, std::env::var("WEIQI_BIND").ok());
    let listener = TcpListener::bind(&bind).await?;
    let address = listener.local_addr()?;

    tracing::info!(
        %address,
        protocol_version = PROTOCOL_VERSION,
        "weiqi-server {} listening (protocol v{})",
        env!("CARGO_PKG_VERSION"),
        PROTOCOL_VERSION
    );
    if address.ip().is_unspecified() {
        tracing::info!(
            "accepting LAN connections; peers should use ws://<this-machine-lan-ip>:{}",
            address.port()
        );
    }
    tracing::info!("press Ctrl-C to shut down");

    weiqi_server::serve(listener, weiqi_server::new_state()).await
}
