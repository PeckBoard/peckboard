//! One UTF-8 JSON value per line. The limit excludes the newline delimiter.

use serde::{Deserialize, Serialize, de::DeserializeOwned};
use serde_json::Value;
use std::io::{self, BufRead, Read, Write};

pub const PROTOCOL_VERSION: u32 = 1;
pub const MAX_FRAME_BYTES: usize = 64 * 1024 * 1024;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum HostFrame {
    Run { request: Request },
    HostResult { result: String },
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum RunnerFrame {
    Ready {
        protocol: u32,
        provider_id: String,
        version: String,
    },
    HostCall {
        name: String,
        input: String,
    },
    Result {
        result: Result<Value, String>,
    },
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Request {
    Describe,
    Models,
    Send { payload: Value },
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Description {
    pub registration: Value,
    pub manifest: Value,
    pub base_prompt: Option<String>,
    pub interrupt_frame: Option<String>,
}

fn oversized() -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, "provider frame exceeds 64 MiB")
}

pub fn read_frame<R: BufRead, T: DeserializeOwned>(input: &mut R) -> io::Result<Option<T>> {
    let mut bytes = Vec::new();
    if input
        .take(MAX_FRAME_BYTES as u64 + 1)
        .read_until(b'\n', &mut bytes)?
        == 0
    {
        return Ok(None);
    }
    if bytes.last() != Some(&b'\n') {
        if bytes.len() > MAX_FRAME_BYTES {
            return Err(oversized());
        }
        return Err(io::Error::new(
            io::ErrorKind::UnexpectedEof,
            "partial provider frame",
        ));
    }
    serde_json::from_slice(&bytes)
        .map(Some)
        .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))
}

#[derive(Default)]
struct FrameBuffer(Vec<u8>);

impl Write for FrameBuffer {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        if bytes.len() > MAX_FRAME_BYTES - self.0.len() {
            return Err(oversized());
        }
        self.0.extend_from_slice(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

pub fn write_frame<W: Write, T: Serialize>(output: &mut W, frame: &T) -> io::Result<()> {
    let mut bytes = FrameBuffer::default();
    serde_json::to_writer(&mut bytes, frame)?;
    output.write_all(&bytes.0)?;
    output.write_all(b"\n")?;
    output.flush()
}
