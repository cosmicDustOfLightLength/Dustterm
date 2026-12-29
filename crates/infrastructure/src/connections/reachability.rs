//! Checks whether a host is alive with a ping, through its port, or both.

use std::{
    io,
    net::{IpAddr, Ipv4Addr, SocketAddr},
    time::Duration,
};

use async_trait::async_trait;
use dustterm_application::connections::reachability::{AliveCheckMethod, HostReachability};
use tokio::{net::TcpStream, sync::Semaphore, task, time::timeout};

const PING_TIMEOUT: Duration = Duration::from_millis(1500);
const PORT_TIMEOUT: Duration = Duration::from_secs(3);
const NAME_TIMEOUT: Duration = Duration::from_secs(3);
const CHECKS_AT_ONCE: usize = 16;

pub struct NetworkReachability {
    running: Semaphore,
}

impl Default for NetworkReachability {
    fn default() -> Self {
        Self {
            running: Semaphore::new(CHECKS_AT_ONCE),
        }
    }
}

#[async_trait]
impl HostReachability for NetworkReachability {
    async fn is_alive(&self, host: &str, port: u16, method: AliveCheckMethod) -> bool {
        let _permit = self.running.acquire().await;
        let host = host.trim().trim_start_matches('[').trim_end_matches(']');
        let Ok(Ok(addresses)) = timeout(NAME_TIMEOUT, tokio::net::lookup_host((host, port))).await
        else {
            return false;
        };
        let addresses: Vec<SocketAddr> = addresses.collect();
        for address in &addresses {
            if method == AliveCheckMethod::Port {
                break;
            }
            if let IpAddr::V4(address) = address.ip()
                && matches!(
                    task::spawn_blocking(move || ping(address)).await,
                    Ok(Ok(true))
                )
            {
                return true;
            }
        }
        if method == AliveCheckMethod::Ping {
            return false;
        }
        for address in addresses {
            match timeout(PORT_TIMEOUT, TcpStream::connect(address)).await {
                Ok(Ok(_)) => return true,
                // The host is alive and says that nothing listens on this port.
                Ok(Err(error))
                    if method == AliveCheckMethod::PingOrPort
                        && error.kind() == io::ErrorKind::ConnectionRefused =>
                {
                    return true;
                }
                _ => {}
            }
        }
        false
    }
}

#[cfg(windows)]
fn ping(address: Ipv4Addr) -> io::Result<bool> {
    use std::{mem::size_of, ptr};
    use windows_sys::Win32::{
        Foundation::INVALID_HANDLE_VALUE,
        NetworkManagement::IpHelper::{
            ICMP_ECHO_REPLY, IP_SUCCESS, IcmpCloseHandle, IcmpCreateFile, IcmpSendEcho,
        },
    };

    const DATA: [u8; 8] = *b"dustterm";
    // Room for the reply, the data and an ICMP error message, aligned for the reply structure.
    let mut reply = [0_u64; (size_of::<ICMP_ECHO_REPLY>() + DATA.len() + 8).div_ceil(8) + 1];
    // SAFETY: Both buffers live during the call and their real sizes are passed; the handle is
    // closed once. A nonzero count means that a complete reply structure was written.
    unsafe {
        let handle = IcmpCreateFile();
        if handle == INVALID_HANDLE_VALUE {
            return Err(io::Error::last_os_error());
        }
        let count = IcmpSendEcho(
            handle,
            u32::from_ne_bytes(address.octets()),
            DATA.as_ptr().cast(),
            DATA.len() as u16,
            ptr::null(),
            reply.as_mut_ptr().cast(),
            size_of_val(&reply) as u32,
            PING_TIMEOUT.as_millis() as u32,
        );
        IcmpCloseHandle(handle);
        Ok(count > 0 && (*reply.as_ptr().cast::<ICMP_ECHO_REPLY>()).Status == IP_SUCCESS)
    }
}

/// Uses the ping socket that Linux gives to ordinary users. Where it is not allowed, only the port
/// is checked.
#[cfg(target_os = "linux")]
fn ping(address: Ipv4Addr) -> io::Result<bool> {
    use std::io::{Read, Write};

    let mut socket = socket2::Socket::new(
        socket2::Domain::IPV4,
        socket2::Type::DGRAM,
        Some(socket2::Protocol::ICMPV4),
    )?;
    socket.set_read_timeout(Some(PING_TIMEOUT))?;
    socket.connect(&SocketAddr::from((address, 0)).into())?;
    // Echo request; the system fills in the checksum and the identifier.
    socket.write_all(&[8, 0, 0, 0, 0, 0, 0, 1])?;
    let mut answer = [0_u8; 64];
    let length = socket.read(&mut answer)?;
    Ok(length >= 8 && answer[0] == 0)
}

#[cfg(not(any(windows, target_os = "linux")))]
fn ping(_address: Ipv4Addr) -> io::Result<bool> {
    Ok(false)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn a_closed_port_is_alive_only_when_the_host_itself_is_asked() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let checker = NetworkReachability::default();
        let alive = |method| checker.is_alive("127.0.0.1", port, method);
        assert!(alive(AliveCheckMethod::Port).await);
        assert!(alive(AliveCheckMethod::PingOrPort).await);
        drop(listener);
        assert!(!alive(AliveCheckMethod::Port).await);
        assert!(alive(AliveCheckMethod::PingOrPort).await);
    }

    #[tokio::test]
    async fn an_unknown_name_is_not_alive() {
        let checker = NetworkReachability::default();
        assert!(!checker.is_alive("missing.invalid", 22, AliveCheckMethod::PingOrPort).await);
    }
}
