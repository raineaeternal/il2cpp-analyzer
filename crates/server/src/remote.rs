//! Loads stack traces from links that visitors enter.
//!
//! Anyone can enter any link, so only public addresses are allowed. Otherwise
//! the server could be used to read pages in its own network.

use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Result, ensure};
use reqwest::dns::{Addrs, Name, Resolve, Resolving};
use reqwest::{Client, Url, redirect};

const MAX_SIZE: usize = 32 * 1024 * 1024;

pub struct Remote {
    client: Client,
}

impl Remote {
    pub fn new() -> Result<Self> {
        let redirects = redirect::Policy::custom(|attempt| {
            if attempt.previous().len() > 5 {
                attempt.error("too many redirects")
            } else if !is_allowed(attempt.url()) {
                attempt.error("the address is not public")
            } else {
                attempt.follow()
            }
        });
        let client = Client::builder()
            .dns_resolver(Arc::new(PublicAddresses))
            // A proxy would look up the name itself.
            .no_proxy()
            .redirect(redirects)
            .timeout(Duration::from_secs(30))
            .build()?;
        Ok(Self { client })
    }

    /// Loads a stack trace, or a log with a stack trace in it.
    pub async fn stacktrace(&self, link: &str) -> Result<String> {
        let url = Url::parse(link)?;
        ensure!(is_allowed(&url), "the address is not public");
        let mut response = self.client.get(url).send().await?.error_for_status()?;
        let mut body = Vec::new();
        while let Some(part) = response.chunk().await? {
            ensure!(body.len() + part.len() <= MAX_SIZE, "the file is too large");
            body.extend_from_slice(&part);
        }
        Ok(from_log(&String::from_utf8_lossy(&body)))
    }
}

/// Keeps only the lines of the crash if the text is a log of the whole device.
pub fn from_log(text: &str) -> String {
    const START: &str = "*** *** *** *** *** *** *** *** *** *** *** *** *** *** *** ***";
    if text.starts_with(START) {
        return text.to_owned();
    }
    let is_crash = |line: &&str| {
        (line.contains("E AndroidRuntime:") || line.contains("E CRASH   :"))
            && !line.contains("at ")
    };
    text.split('\n')
        .filter(is_crash)
        .flat_map(|line| [line, "\n"])
        .collect()
}

/// Checks the parts of a link that `PublicAddresses` does not see.
fn is_allowed(url: &Url) -> bool {
    let host = url.host_str().unwrap_or_default();
    let ip = host.trim_matches(['[', ']']).parse::<IpAddr>();
    matches!(url.scheme(), "http" | "https") && ip.map_or(true, is_public)
}

/// Looks up names, but keeps only public addresses.
struct PublicAddresses;

impl Resolve for PublicAddresses {
    fn resolve(&self, name: Name) -> Resolving {
        Box::pin(async move {
            let found: Vec<SocketAddr> = tokio::net::lookup_host((name.as_str(), 0))
                .await?
                .filter(|address| is_public(address.ip()))
                .collect();
            if found.is_empty() {
                return Err("the address is not public".into());
            }
            Ok(Box::new(found.into_iter()) as Addrs)
        })
    }
}

fn is_public(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(ip) => is_public_v4(ip),
        IpAddr::V6(ip) => {
            let s = ip.segments();
            if let Some(ip) = ip.to_ipv4_mapped() {
                return is_public_v4(ip);
            }
            // Only 2000::/3 is in public use. These parts of it contain IPv4
            // addresses or are reserved: Teredo, documentation and 6to4.
            s[0] & 0xe000 == 0x2000
                && !(s[0] == 0x2001 && (s[1] < 0x0200 || s[1] == 0x0db8))
                && s[0] != 0x2002
        }
    }
}

fn is_public_v4(ip: Ipv4Addr) -> bool {
    let [a, b, c, _] = ip.octets();
    !(ip.is_private()
        || ip.is_loopback()
        || ip.is_link_local()
        || ip.is_documentation()
        || a == 0
        || a >= 224 // Multicast and reserved.
        || (a == 100 && b & 0xc0 == 64) // Networks of providers, and Tailscale.
        || (a == 192 && b == 0 && c == 0)
        || (a == 198 && b & 0xfe == 18))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn allows_only_public_addresses() {
        let allowed = |link: &str| is_allowed(&Url::parse(link).unwrap());
        for link in [
            "https://example.com/log",
            "http://1.1.1.1/",
            "http://[2606:4700::1111]/",
        ] {
            assert!(allowed(link), "{link}");
        }
        for link in [
            "file:///etc/passwd",
            "http://127.0.0.1:5432/",
            "http://2130706433/", // 127.0.0.1 as one number.
            "http://10.0.0.1/",
            "http://192.168.1.1/",
            "http://169.254.169.254/latest/meta-data/",
            "http://100.100.100.100/",
            "http://0.0.0.0/",
            "http://[::1]/",
            "http://[::ffff:127.0.0.1]/",
            "http://[fd00::1]/",
            "http://[fe80::1]/",
        ] {
            assert!(!allowed(link), "{link}");
        }
    }

    #[tokio::test]
    async fn does_not_look_up_local_names() {
        let error = PublicAddresses.resolve("localhost".parse().unwrap()).await;
        assert!(error.is_err());
    }

    #[test]
    fn finds_the_crash_in_a_log() {
        let log = "I Unity: text\nE CRASH   : signal 11\nE AndroidRuntime: at a.b.c\nE CRASH   : #00 pc\n";
        assert_eq!(from_log(log), "E CRASH   : signal 11\nE CRASH   : #00 pc\n");
        let crash = format!("{}\nVersion", ["***"; 16].join(" "));
        assert_eq!(from_log(&crash), crash);
    }
}
