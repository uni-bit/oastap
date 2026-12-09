//! Minimal HTTP/1.1 upstream server with intentional OpenAPI drift for `specwatch` demos.
//!
//! Endpoints:
//! - `GET /v1/pets` — returns a list of pets where `id` is a string (type drift) and `color` is
//!   an undocumented property.
//! - `GET /v1/pets/{id}` — returns a pet with `nickname: null` (nullability drift) and omits
//!   required `name` on `/v1/pets/2`.
//! - `POST /v1/pets` — returns undocumented status `202 Accepted`.

use std::convert::Infallible;
use std::net::SocketAddr;

use bytes::Bytes;
use http::{Method, Request, Response, StatusCode};
use http_body_util::Full;
use hyper::body::Incoming;
use hyper::server::conn::http1;
use hyper::service::service_fn;
use hyper_util::rt::TokioIo;
use tokio::net::TcpListener;

async fn handle(req: Request<Incoming>) -> Result<Response<Full<Bytes>>, Infallible> {
    let (status, body) = match (req.method(), req.uri().path()) {
        (&Method::GET, "/v1/pets") => (
            StatusCode::OK,
            r#"[{"id":"pet-1","name":"Milo","color":"brown"}]"#,
        ),
        (&Method::GET, "/v1/pets/1") => (
            StatusCode::OK,
            r#"{"id":1,"name":"Milo","nickname":null,"color":"brown"}"#,
        ),
        (&Method::GET, "/v1/pets/2") => (StatusCode::OK, r#"{"id":2,"nickname":"Luna"}"#),
        (&Method::POST, "/v1/pets") => (StatusCode::ACCEPTED, r#"{"queued":true,"id":3}"#),
        _ => (StatusCode::NOT_FOUND, r#"{"error":"not found"}"#),
    };

    let res = Response::builder()
        .status(status)
        .header("content-type", "application/json")
        .body(Full::new(Bytes::from_static(body.as_bytes())))
        .expect("valid response");
    Ok(res)
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let addr: SocketAddr = std::env::var("DEMO_LISTEN")
        .unwrap_or_else(|_| "127.0.0.1:3000".to_owned())
        .parse()?;
    let listener = TcpListener::bind(addr).await?;
    eprintln!(
        "drift-demo upstream listening on http://{}",
        listener.local_addr()?
    );
    loop {
        let (stream, _) = listener.accept().await?;
        let _ = stream.set_nodelay(true);
        tokio::spawn(async move {
            let _ = http1::Builder::new()
                .serve_connection(TokioIo::new(stream), service_fn(handle))
                .await;
        });
    }
}
