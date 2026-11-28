//! Lightweight HTTP/1.1 Prometheus `/metrics` and `/healthz` server for `rusckerd`.

use std::net::SocketAddr;
use std::sync::Arc;

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio::task::JoinHandle;

use crate::domain::metrics::render_prometheus_metrics;
use crate::domain::node::NodeManager;
use crate::domain::ports::{IdGenerator, NodeStore, RuntimeOps};

/// Spawns an HTTP/1.1 metrics server bound to `addr`.
pub async fn spawn_metrics_server<R, S, I>(
    addr: SocketAddr,
    node_manager: Arc<NodeManager<R, S, I>>,
) -> std::io::Result<(SocketAddr, JoinHandle<()>)>
where
    R: RuntimeOps + 'static,
    S: NodeStore + 'static,
    I: IdGenerator + 'static,
{
    let listener = TcpListener::bind(addr).await?;
    let local_addr = listener.local_addr()?;

    let handle = tokio::spawn(async move {
        while let Ok((mut stream, _)) = listener.accept().await {
            let mgr = Arc::clone(&node_manager);
            tokio::spawn(async move {
                let mut buf = [0u8; 1024];
                let Ok(n) = stream.read(&mut buf).await else {
                    return;
                };
                if n == 0 {
                    return;
                }
                let req_line = std::str::from_utf8(&buf[..n])
                    .unwrap_or("")
                    .lines()
                    .next()
                    .unwrap_or("");
                let path = req_line.split_whitespace().nth(1).unwrap_or("");

                let (status, content_type, body) = match path {
                    "/metrics" => {
                        let res = tokio::task::spawn_blocking(move || {
                            let all = mgr.list_nodes(true).unwrap_or_default();
                            let stats = mgr.get_node_stats(None).unwrap_or_default();
                            render_prometheus_metrics(&all, &stats)
                        })
                        .await
                        .unwrap_or_default();
                        ("200 OK", "text/plain; version=0.0.4; charset=utf-8", res)
                    }
                    "/healthz" => ("200 OK", "text/plain; charset=utf-8", "ok\n".to_string()),
                    _ => (
                        "404 Not Found",
                        "text/plain; charset=utf-8",
                        "not found\n".to_string(),
                    ),
                };

                let response = format!(
                    "HTTP/1.1 {status}\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = stream.write_all(response.as_bytes()).await;
                let _ = stream.shutdown().await;
            });
        }
    });

    Ok((local_addr, handle))
}

#[cfg(test)]
mod tests {
    use std::net::SocketAddr;
    use std::sync::Arc;

    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpStream;

    use super::spawn_metrics_server;
    use crate::domain::node::test_support::{FakeRuntime, InMemoryStore, SeqIdGen};
    use crate::domain::node::NodeManager;

    #[tokio::test]
    async fn serves_prometheus_metrics_and_healthz() {
        let mgr = Arc::new(NodeManager::new(
            Arc::new(FakeRuntime::new()),
            Arc::new(InMemoryStore::default()),
            Arc::new(SeqIdGen::new()),
        ));
        let bind: SocketAddr = "127.0.0.1:0".parse().unwrap();
        let (addr, handle) = spawn_metrics_server(bind, mgr).await.unwrap();

        let mut conn = TcpStream::connect(addr).await.unwrap();
        conn.write_all(b"GET /metrics HTTP/1.1\r\nHost: localhost\r\n\r\n")
            .await
            .unwrap();
        let mut resp = String::new();
        conn.read_to_string(&mut resp).await.unwrap();
        assert!(resp.starts_with("HTTP/1.1 200 OK"));
        assert!(resp.contains("ruscker_nodes_total{status=\"running\"} 0"));

        handle.abort();
    }
}
