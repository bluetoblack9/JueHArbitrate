//! Process adapter for the line-oriented stdio protocol.
use arbitrate_agent::session::SessionRuntime;
use arbitrate_state::session::Store;
use arbitrate_surfaces::rpc::StdioServer;
use arbitrate_tools::cancel::CancelSignal;
use std::{
    io::{self, Read, Write},
    pin::Pin,
    sync::mpsc,
    task::{Context, Poll, ready},
};
use tokio::{
    io::{AsyncWrite, AsyncWriteExt, BufReader},
    sync::oneshot,
};

use super::{args::Flags, unattended::Command};

pub(super) fn selected(flags: &Flags) -> bool {
    flags.rpc
        && !flags.list
        && !flags.dream
        && flags.benchmark.is_empty()
        && Command::from_flags(flags) != Some(Command::Autopilot)
}

pub(super) async fn run(
    runtime: &SessionRuntime,
    flags: &Flags,
    cancel: &CancelSignal,
) -> Result<(), String> {
    let store = match runtime.store() {
        Some(store) => store.clone(),
        None => Store::resolve().map_err(|e| e.to_string())?,
    };
    let mut server = StdioServer::new(runtime, Some(store), flags.yolo, !flags.no_save);
    let output = RpcOutput::start().map_err(|e| format!("rpc stdout: {e}"))?;
    // Tokio waits for blocking stdin reads at shutdown. Keep the OS read on a
    // dedicated thread so a cancelled connection can exit with stdin still open.
    let (input, mut pipe) = tokio::io::duplex(64 * 1024);
    let (done, mut read_status) = oneshot::channel();
    let (stop, connection) = cancel.child();
    let handle = tokio::runtime::Handle::current();
    std::thread::Builder::new()
        .name("rpc-stdin".into())
        .spawn(move || {
            let mut stdin = io::stdin().lock();
            let mut buf = [0u8; 16384];
            let result = loop {
                match stdin.read(&mut buf) {
                    Ok(0) => break Ok(()),
                    Ok(n) => {
                        if let Err(error) = handle.block_on(pipe.write_all(&buf[..n])) {
                            break Err(error);
                        }
                    }
                    Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                    Err(e) => break Err(e),
                }
            };
            // EOF permits queued requests to finish. A failed read must also
            // interrupt a prompt that is currently waiting for provider events.
            let failed = result.is_err();
            let _ = done.send(result);
            if failed {
                stop.cancel();
            }
        })
        .map_err(|e| format!("rpc stdin: {e}"))?;
    eprintln!("arbitrate rpc: listening on stdin (JSON-RPC 2.0)");
    if let Err(error) = server
        .serve(BufReader::new(input), output, &connection)
        .await
    {
        // The reader publishes the original error before cancelling. Never
        // wait on a blocked stdin read after a write failure or host signal.
        if error.kind() == io::ErrorKind::Interrupted
            && let Ok(Err(input)) = read_status.try_recv()
        {
            return Err(format!("rpc stdin: {input}"));
        }
        return Err(format!("rpc: {error}"));
    }
    read_status
        .await
        .map_err(|_| "rpc stdin thread stopped")?
        .map_err(|e| format!("rpc stdin: {e}"))
}

// A client can stop reading without closing its pipe. Keep blocking OS writes
// off Tokio's blocking pool so dropping the runtime never waits for that client.
// At most one frame is outstanding. Flush waits for the actual stdout result.
struct RpcOutput {
    writer: mpsc::Sender<(Vec<u8>, oneshot::Sender<io::Result<()>>)>,
    pending: Option<oneshot::Receiver<io::Result<()>>>,
}

impl RpcOutput {
    fn start() -> io::Result<Self> {
        let (writer, frames) = mpsc::channel::<(Vec<u8>, oneshot::Sender<io::Result<()>>)>();
        std::thread::Builder::new()
            .name("rpc-stdout".into())
            .spawn(move || {
                for (bytes, done) in frames {
                    let mut out = io::stdout().lock();
                    let _ = done.send(out.write_all(&bytes).and_then(|()| out.flush()));
                }
            })?;
        Ok(Self {
            writer,
            pending: None,
        })
    }
}

impl AsyncWrite for RpcOutput {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        ready!(self.as_mut().poll_flush(cx))?;
        let (done, result) = oneshot::channel();
        self.writer
            .send((buf.to_owned(), done))
            .map_err(|_| io::Error::other("rpc stdout thread stopped"))?;
        self.pending = Some(result);
        Poll::Ready(Ok(buf.len()))
    }

    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        let Some(result) = &mut self.pending else {
            return Poll::Ready(Ok(()));
        };
        let result = ready!(Pin::new(result).poll(cx));
        self.pending = None;
        Poll::Ready(result.map_err(|_| io::Error::other("rpc stdout thread stopped"))?)
    }

    fn poll_shutdown(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        self.poll_flush(cx)
    }
}
