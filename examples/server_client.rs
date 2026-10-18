//! Start a server on an ephemeral port and talk to it with the client.
//!
//! Run with `cargo run --example server_client`.

use std::thread;

use stratum::client::{Client, ScanOptions};
use stratum::server::Server;
use stratum::{Options, SharedDb};

fn main() -> stratum::Result<()> {
    let dir = std::env::temp_dir().join("stratum-example-server");
    let _ = std::fs::remove_dir_all(&dir);
    let db = SharedDb::open(&dir, Options::default())?;

    let server = Server::bind("127.0.0.1:0", db.clone())?;
    let handle = server.handle();
    let addr = server.local_addr();
    let serving = thread::spawn(move || server.serve());
    println!("serving on {addr}");

    let writers: Vec<_> = (0..4)
        .map(|t| {
            thread::spawn(move || -> stratum::Result<()> {
                let mut client = Client::connect(addr)?;
                for i in 0..5 {
                    client.set(format!("user:{t}:{i}").as_bytes(), b"active")?;
                }
                Ok(())
            })
        })
        .collect();
    for w in writers {
        w.join().expect("writer panicked")?;
    }

    let mut client = Client::connect(addr)?;
    let keys = client.scan_keys(&ScanOptions::new().prefix("user:2:"))?;
    println!("user:2 has {} keys", keys.len());
    println!("sequence number: {}", client.sequence()?);

    handle.shutdown();
    serving.join().expect("server panicked")?;
    Ok(())
}
