//! Process entry point for native first-party provider hooks.

use peck_provider_protocol::{
    Description, HostFrame, PROTOCOL_VERSION, Request, RunnerFrame, read_frame, write_frame,
};
use serde_json::Value;
use std::{io, sync::Arc};

pub struct Hooks {
    pub registration: fn() -> Value,
    pub manifest_json: fn() -> String,
    pub refresh_models: fn() -> Option<Value>,
    pub send: fn(&Value) -> Result<(), String>,
    pub base_prompt: Option<fn() -> &'static str>,
    pub interrupt_frame: Option<fn() -> String>,
}

fn receive() -> io::Result<HostFrame> {
    read_frame(&mut io::stdin().lock())?
        .ok_or_else(|| io::Error::new(io::ErrorKind::UnexpectedEof, "host disconnected"))
}

fn emit(frame: &RunnerFrame) -> io::Result<()> {
    write_frame(&mut io::stdout().lock(), frame)
}

fn relay(name: &str, input: &str) -> io::Result<String> {
    emit(&RunnerFrame::HostCall {
        name: name.into(),
        input: input.into(),
    })?;
    match receive()? {
        HostFrame::HostResult { result } => Ok(result),
        _ => Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "expected host_result",
        )),
    }
}

pub fn run(id: &str, version: &str, hooks: Hooks) -> io::Result<()> {
    emit(&RunnerFrame::Ready {
        protocol: PROTOCOL_VERSION,
        provider_id: id.into(),
        version: version.into(),
    })?;
    let HostFrame::Run { request } = receive()? else {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "expected run"));
    };
    // Native hooks may recover from application errors. A failed RPC transport
    // cannot recover framing, so terminate this one-hook process immediately.
    let host = Arc::new(|name: &str, input: &str| {
        relay(name, input).unwrap_or_else(|err| {
            eprintln!("provider host RPC failed: {err}");
            std::process::exit(1)
        })
    });
    let result = peck_plugin_native_host::with_host(host, || match request {
        Request::Describe => {
            let manifest =
                serde_json::from_str(&(hooks.manifest_json)()).map_err(|e| e.to_string())?;
            serde_json::to_value(Description {
                registration: (hooks.registration)(),
                manifest,
                base_prompt: hooks.base_prompt.map(|f| f().to_owned()),
                interrupt_frame: hooks.interrupt_frame.map(|f| f()),
            })
            .map_err(|e| e.to_string())
        }
        Request::Models => Ok((hooks.refresh_models)().unwrap_or(Value::Null)),
        Request::Send { payload } => (hooks.send)(&payload).map(|()| Value::Null),
    });
    emit(&RunnerFrame::Result { result })
}
