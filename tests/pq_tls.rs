//! Post-quantum key exchange of the HTTP client the agent uses for providers and the web.
//!
//! Needs a TLS 1.3 server that reports the group it negotiated, for example nginx built with
//! OpenSSL 3.5 answering `return 200 "group=$ssl_curve"` (MANUAL, "Post-cuántico"):
//!
//!   OPENCLAW_PQ_URL=https://localhost:14433/ OPENCLAW_PQ_CA=cert.pem \
//!     cargo test --test pq_tls -- --ignored

#[tokio::test]
#[ignore = "needs a TLS 1.3 server with ML-KEM (see the module comment)"]
async fn client_negotiates_hybrid_ml_kem() {
    let url = std::env::var("OPENCLAW_PQ_URL").expect("OPENCLAW_PQ_URL");
    let ca = std::fs::read(std::env::var("OPENCLAW_PQ_CA").expect("OPENCLAW_PQ_CA")).unwrap();
    // Same builder as the providers and web_fetch, plus the test server's own CA.
    let client = reqwest::Client::builder()
        .no_proxy()
        .add_root_certificate(reqwest::Certificate::from_pem(&ca).unwrap())
        .build()
        .unwrap();
    let body = client.get(url).send().await.unwrap().text().await.unwrap();
    assert!(body.contains("group=X25519MLKEM768"), "{body}");
}
