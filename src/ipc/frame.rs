use std::io;
use std::time::Duration;

use serde::{Serialize, de::DeserializeOwned};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::time::timeout;

use super::{call_err, pkt, req, resp, ver};

pub(crate) const req_max: usize = 64 << 10;
pub(crate) const resp_max: usize = 128 << 20;
pub(super) const conn_tmo: Duration = Duration::from_secs(3);
const call_tmo: Duration = Duration::from_secs(75);

pub(super) async fn exchange(
    mut io: impl AsyncRead + AsyncWrite + Unpin,
    req: req,
) -> Result<resp, call_err> {
    let scan = matches!(req, req::conn { .. } | req::probe { .. });
    timeout(conn_tmo, write(&mut io, &pkt::new(req), req_max))
        .await
        .map_err(|_| call_err::io(io::Error::from(io::ErrorKind::TimedOut)))?
        .map_err(call_err::io)?;
    let read = read::<pkt<resp>>(&mut io, resp_max);
    let out = if scan {
        read.await
    } else {
        timeout(call_tmo, read)
            .await
            .map_err(|_| call_err::io(io::Error::from(io::ErrorKind::TimedOut)))?
    }
    .map_err(call_err::io)?;
    if out.ver != ver {
        return Err(call_err::proto);
    }
    match out.msg {
        resp::err { msg } => Err(call_err::remote(msg)),
        resp => Ok(resp),
    }
}

pub(crate) async fn read<T: DeserializeOwned>(
    io: &mut (impl AsyncRead + Unpin),
    max: usize,
) -> io::Result<T> {
    let len = io.read_u32().await? as usize;
    if len == 0 || len > max {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "invalid control frame length",
        ));
    }
    let mut data = vec![0; len];
    io.read_exact(&mut data).await?;
    serde_json::from_slice(&data)
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "invalid control message"))
}

pub(crate) async fn write<T: Serialize>(
    io: &mut (impl AsyncWrite + Unpin),
    val: &T,
    max: usize,
) -> io::Result<()> {
    let data =
        serde_json::to_vec(val).map_err(|_| io::Error::other("cannot encode control message"))?;
    if data.len() > max {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "control message is too large",
        ));
    }
    io.write_u32(data.len() as u32).await?;
    io.write_all(&data).await
}
