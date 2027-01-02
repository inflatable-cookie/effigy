//! The one read transport: a bounded connect to a control socket named
//! relative to an already verified directory.
use super::{check, evidence, failure};
use crate::ctx::ObserveContext;
use crate::observe::{Observed, UnknownReason};
use std::io;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::os::unix::ffi::OsStrExt;
use std::time::Duration;

/// A connection target below an already verified directory.
#[derive(Debug, Clone)]
pub enum ObservationTarget {
    UnixSocketAt {
        directory: crate::fs::DirFd,
        name: crate::fs::FileName,
    },
}
#[derive(Debug, PartialEq, Eq)]
pub enum ProbeIo {
    UnixOpen,
}
impl ObserveContext {
    pub fn connect(&self, target: ObservationTarget) -> Observed<ProbeIo> {
        #[cfg(all(test, feature = "fault-injection"))]
        if let Some(injected) = crate::fault::injected() {
            return injected;
        }
        let result = (|| {
            crate::fault_point!(ProbeObservation).map_err(failure)?;
            crate::fault_point!(ProbeConnect).map_err(failure)?;
            check(self, "probe connect")?;
            if crate::store::in_transaction() {
                return Err(UnknownReason::Inconsistent(
                    "socket probe inside transaction".into(),
                ));
            }
            let ObservationTarget::UnixSocketAt { directory, name } = target;
            crate::socket_at::in_directory(&directory, &name, |name| unix(name, self))
                .map_err(failure)??;
            Ok(ProbeIo::UnixOpen)
        })();
        match result {
            Ok(value) => Observed::Verified(value, evidence()),
            Err(reason) => Observed::Unknown(reason),
        }
    }
}
fn pause(cx: &ObserveContext) {
    std::thread::sleep(cx.remaining().min(Duration::from_millis(2)));
}
fn unix(path: &std::path::Path, cx: &ObserveContext) -> Result<(), UnknownReason> {
    let bytes = path.as_os_str().as_bytes();
    // SAFETY: zero is a valid representation of sockaddr_un; fields filled below.
    let mut address: libc::sockaddr_un = unsafe { std::mem::zeroed() };
    if bytes.contains(&0) || bytes.len() >= address.sun_path.len() {
        return Err(UnknownReason::Unparsable("Unix socket path".into()));
    }
    address.sun_family = libc::AF_UNIX as _;
    for (slot, byte) in address.sun_path.iter_mut().zip(bytes) {
        *slot = *byte as _;
    }
    // SAFETY: documented socket family/type/protocol; successful fd owned below.
    let raw = unsafe { libc::socket(libc::AF_UNIX, libc::SOCK_STREAM, 0) };
    if raw < 0 {
        return Err(failure(io::Error::last_os_error()));
    }
    // SAFETY: fresh descriptor returned by socket, sole ownership transferred.
    let fd = unsafe { OwnedFd::from_raw_fd(raw) };
    super::guard::nonblocking(fd.as_raw_fd()).map_err(failure)?;
    // SAFETY: pointer to initialized sockaddr_un and exact allocation size; fd
    // is a live nonblocking AF_UNIX stream, path is NUL terminated.
    let connected = unsafe {
        libc::connect(
            fd.as_raw_fd(),
            (&address as *const libc::sockaddr_un).cast(),
            std::mem::size_of_val(&address) as _,
        )
    };
    if connected == 0 {
        return Ok(());
    }
    let error = io::Error::last_os_error();
    if error.raw_os_error() != Some(libc::EINPROGRESS) {
        return Err(failure(error));
    }
    loop {
        check(cx, "Unix connect")?;
        let mut poll = libc::pollfd {
            fd: fd.as_raw_fd(),
            events: libc::POLLOUT,
            revents: 0,
        };
        // SAFETY: initialized pollfd, one element and zero timeout.
        if unsafe { libc::poll(&mut poll, 1, 0) } > 0 {
            let mut error: libc::c_int = 0;
            let mut size = std::mem::size_of_val(&error) as libc::socklen_t;
            // SAFETY: live socket and writable initialized error/size slots.
            if unsafe {
                libc::getsockopt(
                    fd.as_raw_fd(),
                    libc::SOL_SOCKET,
                    libc::SO_ERROR,
                    (&mut error as *mut libc::c_int).cast(),
                    &mut size,
                )
            } != 0
            {
                return Err(failure(io::Error::last_os_error()));
            }
            return if error == 0 {
                Ok(())
            } else {
                Err(failure(io::Error::from_raw_os_error(error)))
            };
        }
        pause(cx);
    }
}
