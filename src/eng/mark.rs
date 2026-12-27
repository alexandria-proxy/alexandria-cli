use std::io;

use tokio::process::Command;

const cap_net_raw: u32 = 13;

#[repr(C)]
struct cap_hdr {
    ver: u32,
    pid: i32,
}

#[repr(C)]
struct cap_data {
    eff: u32,
    perm: u32,
    inh: u32,
}

pub(super) fn child(cmd: &mut Command, uid: u32, gid: u32) {
    unsafe {
        cmd.pre_exec(move || {
            let hdr = cap_hdr {
                ver: 0x2008_0522,
                pid: 0,
            };
            let bit = 1 << cap_net_raw;
            let data = [
                cap_data {
                    eff: bit,
                    perm: bit,
                    inh: bit,
                },
                cap_data {
                    eff: 0,
                    perm: 0,
                    inh: 0,
                },
            ];
            if libc::prctl(libc::PR_SET_KEEPCAPS, 1, 0, 0, 0) < 0
                || libc::setgroups(0, std::ptr::null()) < 0
                || libc::setgid(gid) < 0
                || libc::setuid(uid) < 0
                || libc::syscall(libc::SYS_capset, &hdr, data.as_ptr()) < 0
                || libc::prctl(
                    libc::PR_CAP_AMBIENT,
                    libc::PR_CAP_AMBIENT_RAISE,
                    cap_net_raw,
                    0,
                    0,
                ) < 0
                || libc::prctl(libc::PR_SET_NO_NEW_PRIVS, 1, 0, 0, 0) < 0
            {
                return Err(io::Error::last_os_error());
            }
            sock_filter()
        });
    }
}

#[cfg(any(target_arch = "aarch64", target_arch = "x86_64"))]
fn sock_filter() -> io::Result<()> {
    const ld: u32 = libc::BPF_LD | libc::BPF_W | libc::BPF_ABS;
    const eq: u32 = libc::BPF_JMP | libc::BPF_JEQ | libc::BPF_K;
    const ge: u32 = libc::BPF_JMP | libc::BPF_JGE | libc::BPF_K;
    const ret: u32 = libc::BPF_RET | libc::BPF_K;
    const and: u32 = libc::BPF_ALU | libc::BPF_AND | libc::BPF_K;
    #[cfg(target_arch = "x86_64")]
    const arch: u32 = 0xc000_003e;
    #[cfg(target_arch = "aarch64")]
    const arch: u32 = 0xc000_00b7;
    let deny = libc::SECCOMP_RET_ERRNO | libc::EPERM as u32;
    let mut filter = [
        ins(ld, 0, 0, 4),
        ins(eq, 1, 0, arch),
        ins(ret, 0, 0, deny),
        ins(ld, 0, 0, 0),
        ins(ge, 12, 0, 0x4000_0000),
        ins(eq, 11, 0, libc::SYS_io_uring_setup as u32),
        ins(eq, 0, 9, libc::SYS_socket as u32),
        ins(ld, 0, 0, 16),
        ins(eq, 7, 0, libc::AF_UNIX as u32),
        ins(eq, 6, 0, libc::AF_NETLINK as u32),
        ins(eq, 2, 0, libc::AF_INET as u32),
        ins(eq, 1, 0, libc::AF_INET6 as u32),
        ins(ret, 0, 0, deny),
        ins(ld, 0, 0, 24),
        ins(and, 0, 0, 15),
        ins(eq, 1, 0, libc::SOCK_RAW as u32),
        ins(ret, 0, 0, libc::SECCOMP_RET_ALLOW),
        ins(ret, 0, 0, deny),
    ];
    let prog = libc::sock_fprog {
        len: filter.len() as u16,
        filter: filter.as_mut_ptr(),
    };
    if unsafe { libc::prctl(libc::PR_SET_SECCOMP, libc::SECCOMP_MODE_FILTER, &prog) } < 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(())
    }
}

#[cfg(any(target_arch = "aarch64", target_arch = "x86_64"))]
fn ins(code: u32, jt: u8, jf: u8, k: u32) -> libc::sock_filter {
    libc::sock_filter {
        code: code as u16,
        jt,
        jf,
        k,
    }
}

#[cfg(not(any(target_arch = "aarch64", target_arch = "x86_64")))]
fn sock_filter() -> io::Result<()> {
    Err(io::ErrorKind::Unsupported.into())
}
