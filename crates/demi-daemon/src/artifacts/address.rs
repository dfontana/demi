//! Startup-only selection of the viewer's network address and HTTP authority.

use std::ffi::OsString;
use std::net::{Ipv4Addr, SocketAddrV4, ToSocketAddrs};
use std::os::unix::ffi::OsStrExt;
use std::time::Duration;

use anyhow::{Context, Result, ensure};
use nix::ifaddrs::getifaddrs;
use nix::net::if_::InterfaceFlags;

use super::Endpoint;
use crate::config::ArtifactsConfig;

impl Endpoint {
    pub(super) async fn resolve(config: &ArtifactsConfig) -> Result<Self> {
        let port = config.port.get();
        let Some(configured) = config.host.clone() else {
            return Ok(Self {
                bind: SocketAddrV4::new(Ipv4Addr::LOCALHOST, port),
                authority: format!("127.0.0.1:{port}"),
            });
        };
        bounded_lookup(Duration::from_secs(2), move || {
            let host = expand_host(&configured, gethostname::gethostname)?;
            let resolved = (host.as_str(), port)
                .to_socket_addrs()
                .with_context(|| format!("could not resolve artifact host {host}"))?;
            let ipv4 = resolved.filter_map(|addr| match addr {
                std::net::SocketAddr::V4(addr) => Some(*addr.ip()),
                std::net::SocketAddr::V6(_) => None,
            });
            let local =
                getifaddrs().context("could not read local interfaces for artifact hosting")?;
            let eligible = local.filter_map(|iface| {
                if !iface.flags.contains(InterfaceFlags::IFF_UP)
                    || iface.flags.contains(InterfaceFlags::IFF_LOOPBACK)
                {
                    return None;
                }
                Some(iface.address?.as_sockaddr_in()?.ip())
            });
            Self::lan(host, port, ipv4, eligible)
        })
        .await
    }

    fn lan(
        host: String,
        port: u16,
        mut resolved: impl Iterator<Item = Ipv4Addr>,
        mut local_up: impl Iterator<Item = Ipv4Addr>,
    ) -> Result<Self> {
        let addr = resolved
            .next()
            .with_context(|| format!("artifact host {host} has no IPv4 address"))?;
        ensure!(
            resolved.all(|other| other == addr),
            "artifact host {host} resolves to multiple IPv4 addresses"
        );
        ensure!(
            !addr.is_loopback(),
            "artifact host {host} resolves to loopback; omit [artifacts].host for loopback hosting"
        );
        ensure!(
            matches!(addr.octets()[0], 1..=223) && local_up.any(|local| local == addr),
            "artifact host {host} must resolve to a unicast IPv4 address on an active local non-loopback interface"
        );
        Ok(Self {
            bind: SocketAddrV4::new(addr, port),
            authority: format!("{host}:{port}"),
        })
    }
}

// OS name/interface services have no portable cancellation or deadline. Use a
// single detached startup thread, not Tokio's blocking pool (which waits at
// runtime drop). A late result is discarded; the worker never binds a socket.
async fn bounded_lookup<T: Send + 'static>(
    deadline: Duration,
    lookup: impl FnOnce() -> Result<T> + Send + 'static,
) -> Result<T> {
    let (tx, rx) = tokio::sync::oneshot::channel();
    std::thread::Builder::new()
        .name("artifact-address".into())
        .spawn(move || {
            let _ = tx.send(lookup());
        })
        .context("could not start artifact host lookup")?;
    tokio::time::timeout(deadline, rx)
        .await
        .context("artifact host lookup timed out")?
        .context("artifact host lookup did not finish")?
}

fn expand_host(configured: &str, hostname: impl FnOnce() -> OsString) -> Result<String> {
    let host = if let Some(suffix) = configured
        .strip_prefix("{hostname}")
        .filter(|suffix| suffix.is_empty() || suffix.starts_with('.'))
    {
        let hostname = hostname();
        let label = hostname
            .as_bytes()
            .split(|b| *b == b'.')
            .next()
            .unwrap_or_default();
        let label = std::str::from_utf8(label).context("system hostname is not UTF-8")?;
        format!("{label}{suffix}")
    } else {
        configured.to_owned()
    };
    let host = host.strip_suffix('.').unwrap_or(&host).to_ascii_lowercase();
    ensure!(
        host.len() <= 253
            && host.split('.').all(|label| {
                !label.is_empty()
                    && label.len() <= 63
                    && !label.starts_with('-')
                    && !label.ends_with('-')
                    && label
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b == b'-')
            })
            && matches!(url::Host::parse(&host), Ok(url::Host::Domain(domain)) if domain == host),
        "[artifacts].host must be a DNS name with optional {{hostname}} as the first label"
    );
    Ok(host)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalizes_dns_names_and_expands_only_the_first_hostname_label() {
        for (input, expected) in [
            ("{hostname}", "workbox"),
            ("{hostname}.HOME", "workbox.home"),
            ("{hostname}.local.", "workbox.local"),
        ] {
            assert_eq!(
                expand_host(input, || "WorkBox.Example.Org".into()).unwrap(),
                expected
            );
        }
        assert_eq!(
            expand_host("OTHER.Local.", || panic!(
                "literal must not inspect system name"
            ))
            .unwrap(),
            "other.local"
        );
        for bad in [
            "",
            " bad.home",
            "work_box.local",
            "x..local",
            "x.local..",
            "-x.local",
            "x-.local",
            "http://x.local",
            "x.local:80",
            "a.local/path",
            "x.local;script-src",
            "x\r\n.local",
            "127.0.0.1",
            "0x7f000001",
            "x.42",
            "${hostname}.local",
            "x{hostname}.home",
            "{hostname}x.local",
            "{hostname}.{hostname}",
        ] {
            assert!(expand_host(bad, || "good".into()).is_err(), "{bad:?}");
        }
        let too_long = format!("{}.local", "x".repeat(64));
        assert!(expand_host(&too_long, OsString::new).is_err());
        assert!(expand_host("{hostname}.local", || "bad_label.example".into()).is_err());
        assert!(expand_host("{hostname}.local", || ".example".into()).is_err());
    }

    #[test]
    fn selects_only_one_distinct_local_unicast_ipv4() {
        let addr = Ipv4Addr::new(192, 168, 1, 7);
        let other = Ipv4Addr::new(192, 168, 1, 8);
        let select = |resolved: &[Ipv4Addr], local: &[Ipv4Addr]| {
            Endpoint::lan(
                "workbox.home".into(),
                80,
                resolved.iter().copied(),
                local.iter().copied(),
            )
        };
        let ep = select(&[addr, addr], &[addr, other]).unwrap();
        assert_eq!(ep.bind, SocketAddrV4::new(addr, 80));
        assert_eq!(ep.url("/r/receipt/"), "http://workbox.home:80/r/receipt/");
        for (resolved, local) in [
            (&[][..], &[addr][..]),
            (&[addr][..], &[other][..]),
            (&[addr, other][..], &[addr, other][..]),
            (&[addr, other][..], &[addr][..]),
        ] {
            assert!(select(resolved, local).is_err());
        }
        assert!(
            select(&[Ipv4Addr::LOCALHOST], &[Ipv4Addr::LOCALHOST])
                .err()
                .unwrap()
                .to_string()
                .contains("loopback")
        );
        for bad in [
            Ipv4Addr::UNSPECIFIED,
            Ipv4Addr::BROADCAST,
            Ipv4Addr::new(224, 0, 0, 1),
        ] {
            assert!(select(&[bad], &[bad]).is_err());
        }
    }

    #[tokio::test]
    async fn stalled_lookup_cannot_keep_startup_waiting() {
        let (release, stalled) = std::sync::mpsc::channel::<()>();
        let result = bounded_lookup(Duration::from_millis(10), move || Ok(stalled.recv())).await;
        assert!(result.unwrap_err().to_string().contains("timed out"));
        drop(release);
    }
}
