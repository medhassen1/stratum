mod common;

use std::io::{BufReader, Read, Write};
use std::net::TcpStream;
use std::thread::{self, JoinHandle};
use std::time::Duration;

use common::temp_dir;
use stratum::protocol::{encode_command, read_value, Value};
use stratum::{Options, Server, ServerConfig, ServerHandle, SharedDb};

struct Running {
    handle: ServerHandle,
    thread: Option<JoinHandle<stratum::Result<()>>>,
}

impl Running {
    fn stop(mut self) {
        self.handle.shutdown();
        self.thread.take().unwrap().join().unwrap().unwrap();
    }
}

fn start_with(name: &str, config: ServerConfig) -> Running {
    let db = SharedDb::open(temp_dir(name), Options::default()).unwrap();
    let server = Server::bind_with("127.0.0.1:0", db.clone(), config).unwrap();
    let handle = server.handle();
    let thread = thread::spawn(move || server.serve());
    Running {
        handle,
        thread: Some(thread),
    }
}

fn start(name: &str) -> Running {
    start_with(name, ServerConfig::default())
}

/// A bare TCP client that speaks the protocol by hand.
struct Raw {
    stream: TcpStream,
    reader: BufReader<TcpStream>,
}

impl Raw {
    fn connect(running: &Running) -> Raw {
        let stream = TcpStream::connect(running.handle.addr()).unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(10)))
            .unwrap();
        let reader = BufReader::new(stream.try_clone().unwrap());
        Raw { stream, reader }
    }

    fn send(&mut self, args: &[&[u8]]) {
        let mut wire = Vec::new();
        encode_command(args, &mut wire);
        self.stream.write_all(&wire).unwrap();
    }

    fn send_raw(&mut self, bytes: &[u8]) {
        self.stream.write_all(bytes).unwrap();
    }

    /// True once the server has closed its side of the connection.
    fn is_closed(&mut self) -> bool {
        let mut byte = [0u8; 1];
        matches!(self.reader.read(&mut byte), Ok(0) | Err(_))
    }

    fn reply(&mut self) -> Value {
        read_value(&mut self.reader)
            .unwrap()
            .expect("server closed the connection")
    }

    fn call(&mut self, args: &[&[u8]]) -> Value {
        self.send(args);
        self.reply()
    }
}

#[test]
fn ping_over_arrays_and_inline_lines() {
    let running = start("ping");
    let mut c = Raw::connect(&running);
    assert_eq!(c.call(&[b"PING"]), Value::Simple("PONG".into()));
    c.send_raw(b"PING\r\n");
    assert_eq!(c.reply(), Value::Simple("PONG".into()));
    c.send_raw(b"ping hello\n");
    assert_eq!(c.reply(), Value::bulk("hello"));
    drop(c);
    running.stop();
}

#[test]
fn set_get_del_round_trip_with_binary_values() {
    let running = start("roundtrip");
    let mut c = Raw::connect(&running);
    let value: Vec<u8> = (0..=255u8).chain([13, 10, 13, 10]).collect();
    assert_eq!(c.call(&[b"SET", b"bin\r\nkey", &value]), Value::ok());
    assert_eq!(c.call(&[b"GET", b"bin\r\nkey"]), Value::Bulk(value));
    assert_eq!(c.call(&[b"GET", b"missing"]), Value::Null);
    assert_eq!(
        c.call(&[b"DEL", b"bin\r\nkey", b"missing"]),
        Value::Integer(1)
    );
    assert_eq!(c.call(&[b"GET", b"bin\r\nkey"]), Value::Null);
    drop(c);
    running.stop();
}

#[test]
fn pipelined_commands_are_answered_in_order() {
    let running = start("pipeline");
    let mut c = Raw::connect(&running);
    let mut wire = Vec::new();
    for i in 0..200u32 {
        let k = format!("k{i:03}");
        encode_command(&[b"SET", k.as_bytes(), b"v"], &mut wire);
        encode_command(&[b"GET", k.as_bytes()], &mut wire);
    }
    encode_command(&[b"PING", b"done"], &mut wire);
    c.send_raw(&wire);
    for _ in 0..200 {
        assert_eq!(c.reply(), Value::ok());
        assert_eq!(c.reply(), Value::bulk("v"));
    }
    assert_eq!(c.reply(), Value::bulk("done"));
    drop(c);
    running.stop();
}

#[test]
fn errors_do_not_close_the_connection() {
    let running = start("errors");
    let mut c = Raw::connect(&running);
    let Value::Error(m) = c.call(&[b"NOPE"]) else {
        panic!("expected an error")
    };
    assert!(m.contains("unknown command 'NOPE'"), "{m}");
    let Value::Error(m) = c.call(&[b"GET"]) else {
        panic!("expected an error")
    };
    assert!(m.contains("wrong number of arguments"), "{m}");
    let Value::Error(m) = c.call(&[b"SET", b"", b"v"]) else {
        panic!("expected an error")
    };
    assert!(m.contains("invalid argument"), "{m}");
    assert_eq!(c.call(&[b"PING"]), Value::Simple("PONG".into()));
    drop(c);
    running.stop();
}

#[test]
fn protocol_violations_get_an_error_and_a_closed_connection() {
    let running = start("violation");
    let mut c = Raw::connect(&running);
    c.send_raw(b"*1\r\n:5\r\n");
    let Value::Error(m) = c.reply() else {
        panic!("expected an error")
    };
    assert!(m.starts_with("ERR protocol error"), "{m}");
    assert!(c.is_closed());

    let mut c = Raw::connect(&running);
    c.send_raw(b"SET \"unterminated value\r\n");
    assert!(matches!(c.reply(), Value::Error(_)));
    assert!(c.is_closed());

    // The server itself is unharmed.
    let mut ok = Raw::connect(&running);
    assert_eq!(ok.call(&[b"PING"]), Value::Simple("PONG".into()));
    assert_eq!(running.handle.stats().protocol_errors, 2);
    drop(ok);
    running.stop();
}

#[test]
fn quit_replies_ok_then_closes() {
    let running = start("quit");
    let mut c = Raw::connect(&running);
    assert_eq!(c.call(&[b"QUIT"]), Value::ok());
    assert!(c.is_closed());
    running.stop();
}

#[test]
fn blank_inline_lines_are_ignored() {
    let running = start("blank");
    let mut c = Raw::connect(&running);
    c.send_raw(b"\r\n\r\n   \r\nPING\r\n");
    assert_eq!(c.reply(), Value::Simple("PONG".into()));
    drop(c);
    running.stop();
}

#[test]
fn large_values_cross_many_tcp_segments() {
    let running = start("large");
    let mut c = Raw::connect(&running);
    let value: Vec<u8> = (0..3 * 1024 * 1024u32).map(|i| (i % 251) as u8).collect();
    assert_eq!(c.call(&[b"SET", b"big", &value]), Value::ok());
    assert_eq!(c.call(&[b"GET", b"big"]), Value::Bulk(value));
    drop(c);
    running.stop();
}

#[test]
fn oversized_bulk_headers_are_refused_without_allocating() {
    let running = start("oversized");
    let mut c = Raw::connect(&running);
    c.send_raw(b"*2\r\n$3\r\nSET\r\n$999999999999\r\n");
    assert!(matches!(c.reply(), Value::Error(_)));
    assert!(c.is_closed());
    running.stop();
}

#[test]
fn many_clients_work_at_once() {
    let running = start("clients");
    let addr = running.handle.addr();
    let workers: Vec<_> = (0..8)
        .map(|t| {
            thread::spawn(move || {
                let stream = TcpStream::connect(addr).unwrap();
                let mut reader = BufReader::new(stream.try_clone().unwrap());
                let mut stream = stream;
                for i in 0..100 {
                    let key = format!("c{t}-{i}");
                    let mut wire = Vec::new();
                    encode_command(&[b"SET", key.as_bytes(), key.as_bytes()], &mut wire);
                    encode_command(&[b"GET", key.as_bytes()], &mut wire);
                    stream.write_all(&wire).unwrap();
                    assert_eq!(read_value(&mut reader).unwrap().unwrap(), Value::ok());
                    assert_eq!(
                        read_value(&mut reader).unwrap().unwrap(),
                        Value::bulk(key.clone())
                    );
                }
            })
        })
        .collect();
    for w in workers {
        w.join().unwrap();
    }
    let mut c = Raw::connect(&running);
    assert_eq!(
        c.call(&[b"SCAN", b"PREFIX", b"c3-", b"KEYS", b"LIMIT", b"1000"]),
        {
            let mut keys: Vec<String> = (0..100).map(|i| format!("c3-{i}")).collect();
            keys.sort();
            Value::Array(keys.into_iter().map(Value::bulk).collect())
        }
    );
    let stats = running.handle.stats();
    assert_eq!(stats.accepted, 9);
    assert_eq!(stats.commands, 8 * 200 + 1);
    drop(c);
    running.stop();
}

#[test]
fn connections_beyond_the_limit_are_turned_away() {
    let running = start_with("limit", ServerConfig { max_connections: 2 });
    let mut a = Raw::connect(&running);
    let mut b = Raw::connect(&running);
    assert_eq!(a.call(&[b"PING"]), Value::Simple("PONG".into()));
    assert_eq!(b.call(&[b"PING"]), Value::Simple("PONG".into()));
    assert_eq!(running.handle.stats().active, 2);

    let mut third = Raw::connect(&running);
    let Value::Error(m) = third.reply() else {
        panic!("expected an error")
    };
    assert!(m.contains("max connections"), "{m}");
    assert!(third.is_closed());
    assert_eq!(running.handle.stats().rejected, 1);

    // Freeing a slot lets a new client in.
    drop(a);
    let mut again = None;
    for _ in 0..200 {
        let mut c = Raw::connect(&running);
        c.send(&[b"PING"]);
        if c.reply() == Value::Simple("PONG".into()) {
            again = Some(c);
            break;
        }
        thread::sleep(Duration::from_millis(10));
    }
    assert!(
        again.is_some(),
        "a slot should free up after a client leaves"
    );
    drop(b);
    drop(again);
    running.stop();
}

#[test]
fn shutdown_wakes_idle_clients_and_serve_returns() {
    let running = start("shutdown");
    let mut idle: Vec<Raw> = (0..5).map(|_| Raw::connect(&running)).collect();
    for c in &mut idle {
        assert_eq!(c.call(&[b"PING"]), Value::Simple("PONG".into()));
    }
    assert_eq!(running.handle.stats().active, 5);
    let addr = running.handle.addr();
    running.stop();
    for c in &mut idle {
        assert!(
            c.is_closed(),
            "idle clients must be disconnected on shutdown"
        );
    }
    assert!(TcpStream::connect_timeout(&addr, Duration::from_millis(300)).is_err());
}

#[test]
fn shutdown_is_idempotent() {
    let running = start("shutdown-twice");
    running.handle.shutdown();
    running.handle.shutdown();
    running.stop();
}

#[test]
fn server_writes_are_durable_after_shutdown_and_reopen() {
    let dir = temp_dir("server-durable");
    {
        let db = SharedDb::open(&dir, Options::new().memtable_bytes(4096)).unwrap();
        let server = Server::bind("127.0.0.1:0", db.clone()).unwrap();
        let handle = server.handle();
        let thread = thread::spawn(move || server.serve());
        let stream = TcpStream::connect(handle.addr()).unwrap();
        let mut reader = BufReader::new(stream.try_clone().unwrap());
        let mut stream = stream;
        let mut wire = Vec::new();
        for i in 0..300u32 {
            let k = format!("key{i:04}");
            encode_command(&[b"SET", k.as_bytes(), &[7u8; 50]], &mut wire);
        }
        encode_command(&[b"DEL", b"key0100"], &mut wire);
        stream.write_all(&wire).unwrap();
        for _ in 0..300 {
            assert_eq!(read_value(&mut reader).unwrap().unwrap(), Value::ok());
        }
        assert_eq!(read_value(&mut reader).unwrap().unwrap(), Value::Integer(1));
        drop(stream);
        handle.shutdown();
        thread.join().unwrap().unwrap();
        db.shutdown().unwrap();
    }
    let db = SharedDb::open(&dir, Options::default()).unwrap();
    assert_eq!(db.dump().unwrap().len(), 299);
    assert_eq!(db.get(b"key0100").unwrap(), None);
    assert_eq!(db.get(b"key0299").unwrap(), Some(vec![7u8; 50]));
}
