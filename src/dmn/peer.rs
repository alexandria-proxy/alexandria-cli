use std::io;
use std::time::Duration;

use tokio::io::{AsyncRead, AsyncWrite};
use tokio::time::timeout;

use super::state::state;
use crate::ipc::{self, pkt, req, resp};

pub(super) const io_tmo: Duration = Duration::from_secs(8);
pub(super) const peer_max: usize = 32;

pub(super) async fn serve(
    io: &mut (impl AsyncRead + AsyncWrite + Unpin),
    st: &state,
) -> io::Result<()> {
    let req = timeout(io_tmo, ipc::read::<pkt<req>>(io, ipc::req_max)).await??;
    let resp = if req.ver == ipc::ver {
        st.handle(req.msg)
            .await
            .unwrap_or_else(|msg| resp::err { msg })
    } else {
        resp::err {
            msg: "incompatible daemon protocol".to_owned(),
        }
    };
    timeout(io_tmo, ipc::write(io, &pkt::new(resp), ipc::resp_max)).await?
}
