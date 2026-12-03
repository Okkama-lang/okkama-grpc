//! okkama-grpc-testserver: the Echo test service on up to three listeners.
//!
//!     okkama-grpc-testserver --plain 127.0.0.1:50061 \
//!         [--tls 127.0.0.1:50062 --mtls 127.0.0.1:50063 --certs DIR]
//!
//! DIR holds server.pem, server-key.pem and ca.pem from scripts/test-certs.sh;
//! --mtls requires client certificates signed by ca.pem. All listeners share
//! one set of counters. Runs until killed.

use grpc_testserver::{Lab, Tls, serve};
use std::path::PathBuf;

fn usage() -> ! {
    eprintln!("usage: okkama-grpc-testserver --plain ADDR [--tls ADDR] [--mtls ADDR] [--certs DIR]");
    std::process::exit(2);
}

#[tokio::main(flavor = "multi_thread", worker_threads = 2)]
async fn main() -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    let mut plain = None;
    let mut tls = None;
    let mut mtls = None;
    let mut certs = PathBuf::from(".test/certs");
    let mut arguments = std::env::args().skip(1);
    while let Some(flag) = arguments.next() {
        let value = arguments.next().unwrap_or_else(|| usage());
        match flag.as_str() {
            "--plain" => plain = Some(value),
            "--tls" => tls = Some(value),
            "--mtls" => mtls = Some(value),
            "--certs" => certs = PathBuf::from(value),
            _ => usage(),
        }
    }
    let plain = plain.unwrap_or_else(|| usage());
    let lab = Lab::default();
    let mut servers = tokio::task::JoinSet::new();
    servers.spawn(serve(tokio::net::TcpListener::bind(&plain).await?, None, lab.clone()));
    let read = |name: &str| std::fs::read(certs.join(name));
    if let Some(address) = tls {
        let material = Tls { certificate: read("server.pem")?, key: read("server-key.pem")?, client_ca: None };
        servers.spawn(serve(tokio::net::TcpListener::bind(&address).await?, Some(material), lab.clone()));
    }
    if let Some(address) = mtls {
        let material =
            Tls { certificate: read("server.pem")?, key: read("server-key.pem")?, client_ca: Some(read("ca.pem")?) };
        servers.spawn(serve(tokio::net::TcpListener::bind(&address).await?, Some(material), lab.clone()));
    }
    println!("okkama-grpc-testserver: listening");
    while let Some(result) = servers.join_next().await {
        result??;
    }
    Ok(())
}
