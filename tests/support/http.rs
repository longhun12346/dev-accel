//! Loopback-only HTTP fixtures using the same Hyper/Tokio infrastructure as the gateway.
use bytes::Bytes;
use http_body_util::{combinators::BoxBody, BodyExt, Full};
use hyper::{server::conn::http1, service::service_fn, Request, Response};
use hyper_util::rt::TokioIo;
use std::sync::Arc;
use tokio::{net::TcpListener, task::JoinHandle};

pub(crate) type TestBody = BoxBody<Bytes, std::io::Error>;

pub(crate) fn body(bytes: impl Into<Bytes>) -> TestBody {
    Full::new(bytes.into())
        .map_err(|never| match never {})
        .boxed()
}

pub(crate) struct HttpFixture {
    pub(crate) url: String,
    task: JoinHandle<()>,
}

impl Drop for HttpFixture {
    fn drop(&mut self) {
        // The JoinSet owned by this task also cancels its connection tasks.
        self.task.abort();
    }
}

pub(crate) async fn fixture(
    handler: impl Fn(Request<hyper::body::Incoming>) -> Response<TestBody> + Send + Sync + 'static,
) -> HttpFixture {
    let listener = TcpListener::bind(("127.0.0.1", 0))
        .await
        .expect("bind loopback HTTP fixture");
    let url = format!("http://{}", listener.local_addr().unwrap());
    let handler = Arc::new(handler);
    let task = tokio::spawn(async move {
        let mut connections = tokio::task::JoinSet::new();
        loop {
            tokio::select! {
                accepted = listener.accept() => {
                    let (socket, _) = accepted.expect("accept HTTP fixture");
                    let handler = handler.clone();
                    connections.spawn(async move {
                        let _ = http1::Builder::new()
                            .serve_connection(
                                TokioIo::new(socket),
                                service_fn(move |request| {
                                    let handler = handler.clone();
                                    async move {
                                        Ok::<_, std::convert::Infallible>(handler(request))
                                    }
                                }),
                            )
                            .await;
                    });
                }
                _ = connections.join_next(), if !connections.is_empty() => {}
            }
        }
    });
    HttpFixture { url, task }
}

pub(crate) async fn tls_fixture(
    host: &str,
    handler: impl Fn(Request<hyper::body::Incoming>) -> Response<TestBody> + Send + Sync + 'static,
) -> (HttpFixture, reqwest::Client) {
    let ca = crate::env::ca::LocalCaBundle::generate().unwrap();
    let root = ca.root_cert_pem.clone();
    let config = crate::gateway::tls::TlsCertCache::new(ca)
        .get_or_issue(host)
        .await
        .unwrap();
    let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let address = listener.local_addr().unwrap();
    let handler = Arc::new(handler);
    let task = tokio::spawn(async move {
        let mut connections = tokio::task::JoinSet::new();
        loop {
            tokio::select! {
                accepted = listener.accept() => {
                    let (socket, _) = accepted.unwrap();
                    let config = config.clone();
                    let handler = handler.clone();
                    connections.spawn(async move {
                        let Ok(stream) = tokio_rustls::TlsAcceptor::from(config).accept(socket).await else { return };
                        let _ = http1::Builder::new().serve_connection(
                            TokioIo::new(stream),
                            service_fn(move |request| {
                                let handler = handler.clone();
                                async move { Ok::<_, std::convert::Infallible>(handler(request)) }
                            }),
                        ).await;
                    });
                }
                _ = connections.join_next(), if !connections.is_empty() => {}
            }
        }
    });
    let client = reqwest::Client::builder()
        .no_proxy()
        .add_root_certificate(reqwest::Certificate::from_pem(root.as_bytes()).unwrap())
        .resolve(host, address)
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .unwrap();
    (
        HttpFixture {
            url: format!("https://{host}"),
            task,
        },
        client,
    )
}
