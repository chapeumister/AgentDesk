use std::io::{self, ErrorKind};

use proto::relay::check_local_relay;
use url::Url;

#[derive(Clone)]
pub struct RelayEndpoint {
    pub(crate) url: Url,
    remote: bool,
}

impl RelayEndpoint {
    pub fn local(address: &str) -> io::Result<Self> {
        let url = check_local_relay(address)
            .map_err(|_| io::Error::new(ErrorKind::InvalidInput, "relay_not_local"))?;
        Ok(Self { url, remote: false })
    }

    /// A relay configured explicitly by the operator. This never accepts plain
    /// WebSocket or certificate exceptions.
    pub fn remote(address: &str) -> io::Result<Self> {
        let invalid = || {
            io::Error::new(
                ErrorKind::InvalidInput,
                "remote relay must be a wss origin without credentials, query, or fragment",
            )
        };
        let url = Url::parse(address).map_err(|_| invalid())?;
        if url.scheme() != "wss"
            || url.host_str().is_none()
            || !url.username().is_empty()
            || url.password().is_some()
            || url.query().is_some()
            || url.fragment().is_some()
            || url.path() != "/"
        {
            return Err(invalid());
        }
        Ok(Self { url, remote: true })
    }

    pub(crate) fn is_remote(&self) -> bool {
        self.remote
    }

    pub(crate) fn socket_host(&self) -> &str {
        // Sending the HTTP request to localhost never involves DNS resolution.
        match self.url.host_str() {
            Some(host) if self.remote => host.trim_start_matches('[').trim_end_matches(']'),
            _ => "127.0.0.1",
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_explicitly_configured_tls_origins_can_use_remote_routing() {
        let local = RelayEndpoint::local("ws://localhost:8787").unwrap();
        assert_eq!(local.socket_host(), "127.0.0.1");
        assert!(!local.is_remote());
        assert!(RelayEndpoint::local("wss://relay.example").is_err());
        let remote = RelayEndpoint::remote("wss://relay.example:443/").unwrap();
        assert!(remote.is_remote());
        assert_eq!(remote.socket_host(), "relay.example");
        for invalid in [
            "ws://relay.example",
            "https://relay.example",
            "wss://user:secret@relay.example",
            "wss://relay.example/?query",
            "wss://relay.example/#fragment",
            "wss://relay.example/custom",
        ] {
            assert!(
                !RelayEndpoint::remote(invalid)
                    .err()
                    .unwrap()
                    .to_string()
                    .contains("secret")
            );
        }
    }
}
