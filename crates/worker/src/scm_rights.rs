//! Passing a file descriptor over a Unix socket (`SCM_RIGHTS`), with a message: for the fork
//! server's sockets to Node (`node_ipc.rs`), and workers' seccomp listeners
//! (`linux_sandbox::threads`).
//!
//! Only one descriptor at a time. The kernel duplicates it into the receiver, so the sender can close
//! its copy right away (except for a macOS bug, see `node_ipc.rs`). SIGPIPE is ignored (Rust's
//! runtime does that at startup), so writing to a closed socket fails with `EPIPE`.

use std::io;
use std::mem::{self, size_of};
use std::os::fd::{AsRawFd, BorrowedFd, FromRawFd, OwnedFd, RawFd};
use std::ptr;

/// Aligned for `cmsghdr`, and large enough for one header with a few descriptors (so that extra
/// ones are received, and closed, instead of truncating the message).
type Control = [u64; 8];

/// Sends the start of `data` (returning how much of it was sent, like `write`) with `fd` attached.
/// `data` must not be empty. The descriptor is attached to the first byte, so the caller writes the
/// rest normally.
pub fn send_with_fd(socket: BorrowedFd, data: &[u8], fd: BorrowedFd) -> io::Result<usize> {
    assert!(
        !data.is_empty(),
        "a descriptor needs at least a byte of data"
    );
    let mut iov = libc::iovec {
        iov_base: data.as_ptr() as *mut libc::c_void,
        iov_len: data.len(),
    };
    let mut control: Control = [0; 8];
    let space = unsafe { libc::CMSG_SPACE(size_of::<RawFd>() as u32) } as usize;
    let mut message: libc::msghdr = unsafe { mem::zeroed() };
    message.msg_iov = &mut iov;
    message.msg_iovlen = 1;
    message.msg_control = control.as_mut_ptr().cast();
    message.msg_controllen = space as _;
    // SAFETY: `control` has room for the header (checked by `CMSG_FIRSTHDR`) and one descriptor.
    unsafe {
        let header = libc::CMSG_FIRSTHDR(&message);
        assert!(!header.is_null());
        (*header).cmsg_level = libc::SOL_SOCKET;
        (*header).cmsg_type = libc::SCM_RIGHTS;
        (*header).cmsg_len = libc::CMSG_LEN(size_of::<RawFd>() as u32) as _;
        ptr::write_unaligned(libc::CMSG_DATA(header).cast::<RawFd>(), fd.as_raw_fd());
    }
    loop {
        let sent = unsafe { libc::sendmsg(socket.as_raw_fd(), &message, 0) };
        if sent >= 0 {
            return Ok(sent as usize);
        }
        let err = io::Error::last_os_error();
        if err.kind() != io::ErrorKind::Interrupted {
            return Err(err);
        }
    }
}

/// Receives into `buf` (returning how much, like `read`: 0 at EOF), and the descriptor attached to
/// it, if any. Closes any extra descriptors. Fails if the kernel discarded descriptors because
/// they didn't fit, or the receiver is out of descriptors (`MSG_CTRUNC`).
pub fn receive_with_fd(socket: BorrowedFd, buf: &mut [u8]) -> io::Result<(usize, Option<OwnedFd>)> {
    let mut iov = libc::iovec {
        iov_base: buf.as_mut_ptr().cast(),
        iov_len: buf.len(),
    };
    let mut control: Control = [0; 8];
    let mut message: libc::msghdr = unsafe { mem::zeroed() };
    message.msg_iov = &mut iov;
    message.msg_iovlen = 1;
    message.msg_control = control.as_mut_ptr().cast();
    message.msg_controllen = size_of::<Control>() as _;
    // So that a descriptor isn't inherited if anything ever `exec`s.
    #[cfg(target_os = "linux")]
    let flags = libc::MSG_CMSG_CLOEXEC;
    #[cfg(not(target_os = "linux"))]
    let flags = 0;
    let received = loop {
        let received = unsafe { libc::recvmsg(socket.as_raw_fd(), &mut message, flags) };
        if received >= 0 {
            break received as usize;
        }
        let err = io::Error::last_os_error();
        if err.kind() != io::ErrorKind::Interrupted {
            return Err(err);
        }
    };
    let mut fd = None;
    // SAFETY: the kernel filled in `control` and `msg_controllen`, and each descriptor it received
    // is new, and owned by nothing else.
    unsafe {
        let mut header = libc::CMSG_FIRSTHDR(&message);
        while !header.is_null() {
            if (*header).cmsg_level == libc::SOL_SOCKET && (*header).cmsg_type == libc::SCM_RIGHTS {
                let data = libc::CMSG_DATA(header).cast::<RawFd>();
                let bytes = (*header).cmsg_len as usize - libc::CMSG_LEN(0) as usize;
                for i in 0..bytes / size_of::<RawFd>() {
                    let owned = OwnedFd::from_raw_fd(ptr::read_unaligned(data.add(i)));
                    // Extras are dropped (closed).
                    fd.get_or_insert(owned);
                }
            }
            header = libc::CMSG_NXTHDR(&message, header);
        }
    }
    if message.msg_flags & libc::MSG_CTRUNC != 0 {
        return Err(io::Error::other(
            "a file descriptor was discarded (MSG_CTRUNC)",
        ));
    }
    Ok((received, fd))
}

#[cfg(test)]
mod tests {
    use std::io::{Read, Write};
    use std::os::fd::AsFd;
    use std::os::unix::net::UnixStream;

    use super::*;

    #[test]
    fn passes_a_descriptor() {
        let (a, b) = UnixStream::pair().unwrap();
        let (sent, mut peer) = UnixStream::pair().unwrap();
        assert_eq!(send_with_fd(a.as_fd(), b"hi", sent.as_fd()).unwrap(), 2);
        let mut buf = [0; 8];
        let (received, fd) = receive_with_fd(b.as_fd(), &mut buf).unwrap();
        assert_eq!(&buf[..received], b"hi");
        // It's the same socket.
        UnixStream::from(fd.unwrap()).write_all(b"x").unwrap();
        let mut byte = [0];
        peer.read_exact(&mut byte).unwrap();
        assert_eq!(&byte, b"x");
    }

    #[test]
    fn eof() {
        let (a, b) = UnixStream::pair().unwrap();
        drop(a);
        let (received, fd) = receive_with_fd(b.as_fd(), &mut [0; 8]).unwrap();
        assert_eq!((received, fd.is_none()), (0, true));
    }
}
