mod common;

use std::thread::{self, JoinHandle};
use std::time::Duration;

use common::temp_dir;
use stratum::client::Client;
use stratum::{Options, Server, ServerHandle, SharedDb};

struct Running {
    handle: ServerHandle,
    thread: Option<JoinHandle<stratum::Result<()>>>,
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
