mod common;

use std::thread::{self, JoinHandle};
use std::time::Duration;

use common::temp_dir;
use stratum::client::{Client, ScanOptions};
use stratum::protocol::Value;
use stratum::{Options, Server, ServerHandle, SharedDb};

struct Running {
    handle: ServerHandle,
    thread: Option<JoinHandle<stratum::Result<()>>>,
    db: SharedDb,
}

impl Running {
    fn client(&self) -> Client {
        let c = Client::connect(self.handle.addr()).unwrap();
        c.set_timeout(Some(Duration::from_secs(10))).unwrap();
        c
    }

    fn stop(mut self) {
        self.handle.shutdown();
        self.thread.take().unwrap().join().unwrap().unwrap();
    }
}

fn start(name: &str) -> Running {
    let db = SharedDb::open(temp_dir(name), Options::default()).unwrap();
    let server = Server::bind("127.0.0.1:0", db.clone()).unwrap();
    let handle = server.handle();
    let thread = thread::spawn(move || server.serve());
    Running {
        handle,
        thread: Some(thread),
        db,
    }
}

#[test]
fn basic_commands() {
    let running = start("c-basic");
    let mut c = running.client();
    c.ping().unwrap();
    assert_eq!(c.get(b"k").unwrap(), None);
    c.set(b"k", b"v").unwrap();
    assert_eq!(c.get(b"k").unwrap(), Some(b"v".to_vec()));
    assert_eq!(c.exists(&[b"k", b"nope"]).unwrap(), 1);
    assert_eq!(c.delete(&[b"k", b"nope"]).unwrap(), 1);
    assert_eq!(c.get(b"k").unwrap(), None);
    c.quit().unwrap();
    running.stop();
}

#[test]
fn multi_get_and_multi_set() {
    let running = start("c-multi");
    let mut c = running.client();
    c.multi_set(&[(b"a", b"1"), (b"b", b"2"), (b"c", b"3")])
        .unwrap();
    assert_eq!(
        c.multi_get(&[b"c", b"x", b"a"]).unwrap(),
        vec![Some(b"3".to_vec()), None, Some(b"1".to_vec())]
    );
    assert!(c.multi_get(&[]).is_err(), "MGET needs at least one key");
    running.stop();
}

#[test]
fn scan_with_every_option() {
    let running = start("c-scan");
    let mut c = running.client();
    for (k, v) in [
        ("a1", "1"),
        ("a2", "2"),
        ("b1", "3"),
        ("b2", "4"),
        ("c1", "5"),
    ] {
        c.set(k.as_bytes(), v.as_bytes()).unwrap();
    }
    let keys = |rows: Vec<Vec<u8>>| -> Vec<String> {
        rows.into_iter()
            .map(|k| String::from_utf8(k).unwrap())
            .collect()
    };
    assert_eq!(c.scan(&ScanOptions::new()).unwrap().len(), 5);
    assert_eq!(
        keys(
            c.scan_keys(&ScanOptions::new().from("a2").to("c1"))
                .unwrap()
        ),
        ["a2", "b1", "b2"]
    );
    assert_eq!(
        keys(c.scan_keys(&ScanOptions::new().prefix("b")).unwrap()),
        ["b1", "b2"]
    );
    assert_eq!(
        keys(c.scan_keys(&ScanOptions::new().limit(2)).unwrap()),
        ["a1", "a2"]
    );
    assert_eq!(
        keys(c.scan_keys(&ScanOptions::new().reverse().limit(2)).unwrap()),
        ["c1", "b2"]
    );
    let rows = c.scan(&ScanOptions::new().prefix("a")).unwrap();
    assert_eq!(
        rows,
        vec![
            (b"a1".to_vec(), b"1".to_vec()),
            (b"a2".to_vec(), b"2".to_vec())
        ]
    );
    assert!(c.scan(&ScanOptions::new().prefix("a").from("b")).is_err());
    running.stop();
}

#[test]
fn server_errors_become_protocol_errors_and_the_connection_survives() {
    let running = start("c-errors");
    let mut c = running.client();
    let err = c.set(b"", b"v").unwrap_err();
    assert!(err.is_protocol(), "{err}");
    assert!(err.to_string().contains("invalid argument"), "{err}");
    let err = c.command(&[b"NOPE"]).unwrap_err();
    assert!(err.to_string().contains("unknown command"), "{err}");
    assert_eq!(
        c.raw_command(&[b"NOPE"]).unwrap().clone(),
        Value::error("ERR unknown command 'NOPE'")
    );
    c.ping().unwrap();
    running.stop();
}

#[test]
fn pipeline_returns_every_reply_including_errors() {
    let running = start("c-pipeline");
    let mut c = running.client();
    let replies = c
        .pipeline(&[
            vec![b"SET", b"a", b"1"],
            vec![b"BOGUS"],
            vec![b"GET", b"a"],
            vec![b"DEL", b"a"],
            vec![b"GET", b"a"],
        ])
        .unwrap();
    assert_eq!(replies.len(), 5);
    assert_eq!(replies[0], Value::ok());
    assert!(matches!(replies[1], Value::Error(_)));
    assert_eq!(replies[2], Value::bulk("1"));
    assert_eq!(replies[3], Value::Integer(1));
    assert_eq!(replies[4], Value::Null);
    assert!(c.pipeline(&[]).unwrap().is_empty());
    running.stop();
}

#[test]
fn stats_flush_compact_and_sequence() {
    let running = start("c-maint");
    let mut c = running.client();
    for i in 0..10u8 {
        c.set(&[b'k', i], b"v").unwrap();
    }
    assert_eq!(c.sequence().unwrap(), 10);
    c.flush().unwrap();
    assert_eq!(running.db.stats().num_tables, 1);
    assert_eq!(c.compact(false).unwrap(), 0);
    assert_eq!(c.compact(true).unwrap(), 1);
    let stats = c.stats().unwrap();
    assert!(stats.contains("puts:               10"), "{stats}");
    assert!(stats.contains("sequence:           10"), "{stats}");
    running.stop();
}

#[test]
fn connecting_to_a_closed_port_is_an_io_error() {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    drop(listener);
    let err = Client::connect(addr).unwrap_err();
    assert!(matches!(err, stratum::Error::Io(_)), "{err}");
    let err = Client::connect_timeout(&addr, Duration::from_millis(500)).unwrap_err();
    assert!(matches!(err, stratum::Error::Io(_)), "{err}");
}

#[test]
fn a_dropped_server_surfaces_as_an_error_not_a_hang() {
    let running = start("c-dropped");
    let mut c = running.client();
    c.ping().unwrap();
    running.stop();
    let err = c.ping().unwrap_err();
    assert!(
        matches!(err, stratum::Error::Io(_) | stratum::Error::Protocol(_)),
        "{err}"
    );
}

#[test]
fn concurrent_clients_see_each_others_writes() {
    let running = start("c-concurrent");
    let addr = running.handle.addr();
    let workers: Vec<_> = (0..6u8)
        .map(|t| {
            thread::spawn(move || {
                let mut c = Client::connect(addr).unwrap();
                for i in 0..50u8 {
                    c.set(&[b't', t, i], &[t, i]).unwrap();
                }
            })
        })
        .collect();
    for w in workers {
        w.join().unwrap();
    }
    let mut c = running.client();
    let rows = c.scan(&ScanOptions::new().limit(1000)).unwrap();
    assert_eq!(rows.len(), 300);
    assert!(rows.windows(2).all(|w| w[0].0 < w[1].0));
    assert_eq!(running.db.stats().puts, 300);
    running.stop();
}
