use tokio::net::TcpStream;

pub struct CoreIpcClient {
    addr: String,
}

impl CoreIpcClient {
    pub fn new(addr: impl Into<String>) -> Self {
        Self { addr: addr.into() }
    }

    pub async fn check_health(&self) -> bool {
        TcpStream::connect(&self.addr).await.is_ok()
    }
}
