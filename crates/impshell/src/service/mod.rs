//! A service behind one of the device's own tunnels: its kept secret, the plain connection through the tunnel and the answer read from it.

use crate::net::dial::{self, Wire};
use crate::storage::Data;
use crate::wifi::radio::NetworkDown;
use r1_funcore::codec::http::{BAD_CHUNKS, Framing, Head, POST, READ_BYTES};
use r1_funcore::domain::service;
use r1_funcore::domain::tunnel::Name;
use std::io::{self, Read, Write};
use std::net::{SocketAddr, SocketAddrV4};

/// The handle of one service's kept secret and of the plain requests through its tunnel.
#[derive(Clone)]
pub struct Handle {
    name: Name,
    data: Data,
}

impl Handle {
    /// The handle of the service's files on `data`, narrowed to the service's directory.
    pub fn new(name: Name, data: Data) -> Handle {
        Handle { name, data }
    }

    /// Waits until the partition is mounted or given up; true if mounted.
    pub fn wait_decided(&self) -> bool {
        self.data.wait_decided()
    }

    /// The secret kept, or none.
    pub fn secret(&self) -> io::Result<Option<String>> {
        let text = self.data.text(service::directory(self.name), service::secret_file(self.name))?;
        Ok(text.as_deref().and_then(service::parse_secret).map(str::to_string))
    }

    /// True where a secret is kept.
    pub fn has_secret(&self) -> io::Result<bool> {
        Ok(self.secret()?.is_some())
    }

    /// Keeps `secret` as the service's.
    pub fn keep_secret(&self, secret: &str) -> io::Result<()> {
        self.data.put(
            service::directory(self.name),
            service::secret_file(self.name),
            service::to_file_text(secret).as_bytes(),
        )
    }

    /// Forgets the secret kept.
    pub fn forget_secret(&self) -> io::Result<()> {
        self.data.remove(service::directory(self.name), service::secret_file(self.name))
    }

    /// A file kept beside the secret, or none.
    pub fn text(&self, file: &str) -> io::Result<Option<String>> {
        self.data.text(service::directory(self.name), file)
    }

    /// Keeps `content` in a file beside the secret.
    pub fn put(&self, file: &str, content: &[u8]) -> io::Result<()> {
        self.data.put(service::directory(self.name), file, content)
    }

    /// Removes a file kept beside the secret.
    pub fn remove(&self, file: &str) -> io::Result<()> {
        self.data.remove(service::directory(self.name), file)
    }

    /// Opens a plain connection to `address` through the service's tunnel.
    pub fn connect(&self, address: SocketAddrV4, down: &NetworkDown) -> io::Result<Connection> {
        let wire = dial::connect_through(SocketAddr::V4(address), self.name.to_interface(), down)?;
        Ok(Connection { wire, input: Vec::new(), body: Vec::new(), offset: 0, head: None, framing: None })
    }

    /// Sends `request` to `address` through the tunnel and reads the head of its answer.
    pub fn ask(&self, address: SocketAddrV4, request: &[u8], down: &NetworkDown) -> io::Result<Connection> {
        let mut connection = self.connect(address, down)?;
        connection.send(request)?;
        connection.read_head()?;
        Ok(connection)
    }
}

fn read_more(wire: &mut Wire, input: &mut Vec<u8>) -> io::Result<bool> {
    let length = input.len();
    input.resize(length + READ_BYTES, 0);
    let result = wire.read(&mut input[length..]);
    input.truncate(length + *result.as_ref().unwrap_or(&0));
    Ok(result? > 0)
}

/// An answer over a plain connection through the tunnel: what is written to it, and its head and `Read` over its body.
pub struct Connection {
    wire: Wire,
    input: Vec<u8>,
    body: Vec<u8>,
    offset: usize,
    head: Option<Head>,
    framing: Option<Framing>,
}

impl Connection {
    /// Sends `bytes` on the connection.
    pub fn send(&mut self, bytes: &[u8]) -> io::Result<()> {
        self.wire.write_all(bytes)
    }

    /// Reads the head of the answer; returns its status.
    pub fn read_head(&mut self) -> io::Result<u16> {
        let head = loop {
            match Head::take(&mut self.input) {
                Ok(Some(head)) => break head,
                Ok(None) if read_more(&mut self.wire, &mut self.input)? => {}
                Ok(None) => {
                    return Err(io::Error::new(io::ErrorKind::UnexpectedEof, service::NO_ANSWER));
                }
                Err(error) => return Err(io::Error::new(io::ErrorKind::InvalidData, error.message())),
            }
        };
        let (framing, _) = Framing::from_head(&head, POST)
            .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, service::NO_ANSWER))?;
        let status = head.status;
        (self.head, self.framing) = (Some(head), Some(framing));
        Ok(status)
    }

    /// The status of the head.
    pub fn status(&self) -> u16 {
        self.head.as_ref().map_or(0, |head| head.status)
    }

    /// Waits at most `timeout` for each read from here on.
    pub fn set_timeout(&mut self, timeout: std::time::Duration) {
        self.wire.set_timeout(timeout);
    }

    /// Reads the body whole.
    pub fn read_body(&mut self) -> io::Result<Vec<u8>> {
        let mut body = Vec::new();
        self.read_to_end(&mut body)?;
        Ok(body)
    }

    fn refill(&mut self) -> io::Result<()> {
        self.body.clear();
        self.offset = 0;
        if self.input.is_empty() && !read_more(&mut self.wire, &mut self.input)? {
            return if self.framing.as_mut().is_some_and(Framing::close) {
                Ok(())
            } else {
                Err(io::Error::new(io::ErrorKind::UnexpectedEof, service::NO_ANSWER))
            };
        }
        self.framing
            .as_mut()
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, service::NO_ANSWER))?
            .take(&mut self.input, &mut self.body)
            .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, BAD_CHUNKS))
    }
}

impl Read for Connection {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        while self.offset == self.body.len() {
            if self.framing.as_ref().is_some_and(Framing::is_ended) {
                return Ok(0);
            }
            self.refill()?;
        }
        let count = buffer.len().min(self.body.len() - self.offset);
        buffer[..count].copy_from_slice(&self.body[self.offset..self.offset + count]);
        self.offset += count;
        Ok(count)
    }
}
