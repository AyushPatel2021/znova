//! One kept-alive request over loopback through the listener (docs/decisions.md 8 "Listener
//! limits"): the socket wrapper (a read count, the write deadline), the clock (the head and idle
//! waits armed again for every request, the idle list), and hyper's HTTP/1 connection, with a router
//! answering `/` with two bytes. Client and server share one thread, so the client's cost is in the
//! number too, the same in every run.
//!
//! `listener <iterations>`: `tools/bench.py` runs it under valgrind with 0 and with N iterations and
//! divides the difference by N, so start-up cancels out.

use std::time::Duration;

use axum::Router;
use axum::routing::get;
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
use zn_egress::{Destination, Egress, Operator};
use zn_server::listener::{Limits, Listener};

const GET: &[u8] = b"GET / HTTP/1.1\r\nHost: t.test\r\n\r\n";
/// The end of every answer: its head's end and the body.
const END: &[u8] = b"\r\n\r\nok";

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let n: u64 = std::env::args().nth(1).map_or(Ok(1), |a| a.parse())?;
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?;
    runtime.block_on(async move {
        let tcp = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
        let listener = Listener::new(tcp, Limits::api())?;
        let addr = listener.local_addr()?;
        let router = Router::new().route("/", get(|| async { "ok" }));
        let (stop, stopped) = tokio::sync::oneshot::channel::<()>();
        let server = tokio::spawn(listener.serve(router, async move {
            let _ = stopped.await;
        }));
        let operator = Destination::Operator(Operator::new(&format!("http://{addr}"))?);
        let mut stream = Egress::new()?
            .connect_checked(&operator, "127.0.0.1", addr.port(), Duration::from_secs(5))
            .await?
            .into_stream();
        let mut answer = vec![0_u8; 4096];
        for _ in 0..n {
            stream.write_all(GET).await?;
            let mut len = 0;
            while !answer[..len].ends_with(END) {
                if len == answer.len() {
                    return Err("an answer longer than expected".into());
                }
                let read = stream.read(&mut answer[len..]).await?;
                if read == 0 {
                    return Err("closed before the answer".into());
                }
                len += read;
            }
        }
        drop(stream);
        let _ = stop.send(());
        server.await?;
        Ok(())
    })
}
