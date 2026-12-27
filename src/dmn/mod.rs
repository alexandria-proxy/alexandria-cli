use std::io;

pub use unix::run;

mod peer;
mod state;
mod unix;

pub(crate) async fn stop() -> io::Result<()> {
    let mut term = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())?;
    tokio::select! {
        err = tokio::signal::ctrl_c() => err,
        _ = term.recv() => Ok(()),
    }
}
