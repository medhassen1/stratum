//! A TCP server for [`SharedDb`], speaking the protocol in
//! [`crate::protocol`].
//!
//! One thread serves each connection. Replies are buffered and flushed when
//! the client has nothing more queued, so pipelined requests cost one write.
//! Shutdown closes every open socket, which wakes threads blocked in a read,
//! and then joins them all.

use std::collections::HashMap;
use std::io::{BufReader, BufWriter, Write};
use std::net::{Shutdown, SocketAddr, TcpListener, TcpStream, ToSocketAddrs};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use crate::commands::execute;
use crate::error::{Error, Result};
use crate::protocol::{read_command, Value};
use crate::shared::SharedDb;

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|e| e.into_inner())
}

/// Tunables for [`Server`].
#[derive(Clone, Debug)]
pub struct ServerConfig {
    /// Connections beyond this many are told so and closed.
    pub max_connections: usize,
}

impl Default for ServerConfig {
    fn default() -> Self {
        ServerConfig {
            max_connections: 256,
        }
    }
}

/// Counters describing a running server.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ServerStats {
    /// Connections currently open.
    pub active: usize,
    /// Connections accepted since the server started.
    pub accepted: u64,
    /// Connections turned away because the limit was reached.
    pub rejected: u64,
    /// Commands executed.
    pub commands: u64,
    /// Connections closed because the client sent invalid protocol.
    pub protocol_errors: u64,
}

#[derive(Debug, Default)]
struct State {
    shutdown: AtomicBool,
    streams: Mutex<HashMap<u64, TcpStream>>,
    next_id: AtomicU64,
    active: AtomicUsize,
    accepted: AtomicU64,
    rejected: AtomicU64,
    commands: AtomicU64,
    protocol_errors: AtomicU64,
}

impl State {
    fn stats(&self) -> ServerStats {
        ServerStats {
            active: self.active.load(Ordering::SeqCst),
            accepted: self.accepted.load(Ordering::SeqCst),
            rejected: self.rejected.load(Ordering::SeqCst),
            commands: self.commands.load(Ordering::SeqCst),
            protocol_errors: self.protocol_errors.load(Ordering::SeqCst),
        }
    }

    /// Close every open connection so blocked readers wake up.
    fn close_connections(&self) {
        for stream in lock(&self.streams).values() {
            let _ = stream.shutdown(Shutdown::Both);
        }
    }
}

/// A bound, not yet running, server.
#[derive(Debug)]
pub struct Server {
    listener: TcpListener,
    db: SharedDb,
    config: ServerConfig,
    state: Arc<State>,
    addr: SocketAddr,
}

/// Controls a server from another thread.
#[derive(Clone, Debug)]
pub struct ServerHandle {
    addr: SocketAddr,
    state: Arc<State>,
}

impl ServerHandle {
    /// The address the server is listening on.
    pub fn addr(&self) -> SocketAddr {
        self.addr
    }

    pub fn stats(&self) -> ServerStats {
        self.state.stats()
    }

    /// Ask the server to stop. [`Server::serve`] returns once every
    /// connection has been closed and joined. Safe to call repeatedly.
    pub fn shutdown(&self) {
        self.state.shutdown.store(true, Ordering::SeqCst);
        // `accept` blocks, so poke it with a throwaway connection.
        let mut target = self.addr;
        if target.ip().is_unspecified() {
            target.set_ip(if target.is_ipv4() {
                std::net::Ipv4Addr::LOCALHOST.into()
            } else {
                std::net::Ipv6Addr::LOCALHOST.into()
            });
        }
        let _ = TcpStream::connect_timeout(&target, Duration::from_secs(1));
    }
}

impl Server {
    /// Bind to `addr` (use port 0 for an ephemeral one).
    pub fn bind(addr: impl ToSocketAddrs, db: SharedDb) -> Result<Server> {
        Self::bind_with(addr, db, ServerConfig::default())
    }

    pub fn bind_with(
        addr: impl ToSocketAddrs,
        db: SharedDb,
        config: ServerConfig,
    ) -> Result<Server> {
        let listener = TcpListener::bind(addr)?;
        let addr = listener.local_addr()?;
        Ok(Server {
            listener,
            db,
            config,
            state: Arc::new(State::default()),
            addr,
        })
    }

    pub fn local_addr(&self) -> SocketAddr {
        self.addr
    }

    /// A handle that can stop this server and read its counters.
    pub fn handle(&self) -> ServerHandle {
        ServerHandle {
            addr: self.addr,
            state: Arc::clone(&self.state),
        }
    }

    /// Accept connections until [`ServerHandle::shutdown`] is called. Blocks.
    pub fn serve(self) -> Result<()> {
        let mut workers: Vec<JoinHandle<()>> = Vec::new();
        let mut failure: Option<Error> = None;
        for incoming in self.listener.incoming() {
            if self.state.shutdown.load(Ordering::SeqCst) {
                break;
            }
            let stream = match incoming {
                Ok(s) => s,
                Err(e) if is_transient(&e) => continue,
                Err(e) => {
                    failure = Some(e.into());
                    break;
                }
            };
            if self.state.active.load(Ordering::SeqCst) >= self.config.max_connections {
                self.state.rejected.fetch_add(1, Ordering::SeqCst);
                reject(stream);
                continue;
            }
            match self.spawn_connection(stream) {
                Ok(handle) => workers.push(handle),
                Err(e) => {
                    failure = Some(e);
                    break;
                }
            }
            workers.retain(|w| !w.is_finished());
        }
        self.state.shutdown.store(true, Ordering::SeqCst);
        self.state.close_connections();
        for worker in workers {
            let _ = worker.join();
        }
        match failure {
            Some(e) => Err(e),
            None => Ok(()),
        }
    }

    fn spawn_connection(&self, stream: TcpStream) -> Result<JoinHandle<()>> {
        let id = self.state.next_id.fetch_add(1, Ordering::SeqCst);
        lock(&self.state.streams).insert(id, stream.try_clone()?);
        self.state.accepted.fetch_add(1, Ordering::SeqCst);
        self.state.active.fetch_add(1, Ordering::SeqCst);
        // Shutdown may have begun between accept and registration.
        if self.state.shutdown.load(Ordering::SeqCst) {
            let _ = stream.shutdown(Shutdown::Both);
        }
        let db = self.db.clone();
        let state = Arc::clone(&self.state);
        let handle = thread::Builder::new()
            .name(format!("stratum-conn-{id}"))
            .spawn(move || {
                serve_connection(stream, &db, &state);
                lock(&state.streams).remove(&id);
                state.active.fetch_sub(1, Ordering::SeqCst);
            })?;
        Ok(handle)
    }
}

fn is_transient(e: &std::io::Error) -> bool {
    use std::io::ErrorKind::*;
    matches!(
        e.kind(),
        Interrupted | ConnectionAborted | ConnectionReset | WouldBlock
    )
}

fn reject(mut stream: TcpStream) {
    let _ = stream.write_all(b"-ERR max connections reached\r\n");
    let _ = stream.shutdown(Shutdown::Both);
}

/// Serve one client until it quits, disconnects or misbehaves.
fn serve_connection(stream: TcpStream, db: &SharedDb, state: &State) {
    let _ = stream.set_nodelay(true);
    let Ok(read_half) = stream.try_clone() else {
        return;
    };
    let mut reader = BufReader::new(read_half);
    let mut writer = BufWriter::new(stream);
    let mut out = Vec::new();
    loop {
        let reply = match read_command(&mut reader) {
            Ok(None) => break,
            Ok(Some(args)) if args.is_empty() => continue,
            Ok(Some(args)) => {
                state.commands.fetch_add(1, Ordering::SeqCst);
                execute(db, &args)
            }
            Err(Error::Protocol(msg)) => {
                state.protocol_errors.fetch_add(1, Ordering::SeqCst);
                let _ = writer
                    .write_all(&Value::error(format!("ERR protocol error: {msg}")).to_bytes());
                break;
            }
            Err(_) => break,
        };
        out.clear();
        reply.value.encode(&mut out);
        if writer.write_all(&out).is_err() {
            break;
        }
        // Flush only when the client has nothing else queued: pipelining.
        if (reply.close || reader.buffer().is_empty()) && writer.flush().is_err() {
            break;
        }
        if reply.close {
            break;
        }
    }
    let _ = writer.flush();
    let _ = writer.get_ref().shutdown(Shutdown::Both);
}
