//! Where a channel connects and how.
use crate::failure::Failure;
use std::time::Duration;
use tonic::transport::{Certificate, ClientTlsConfig, Endpoint, Identity, Uri};

/// TLS. The server's certificate chain is always verified, against `ca`
/// (PEM) or else the system's roots, and its name against the target's host
/// or `domain`; there is no mode without verification.
#[derive(Clone, Default)]
pub struct Tls {
    /// Trusted roots, PEM; none for the system's.
    pub ca: Option<Vec<u8>>,
    /// A client certificate chain and its key, PEM (mutual TLS).
    pub identity: Option<(Vec<u8>, Vec<u8>)>,
    /// The name to verify instead of the target's host.
    pub domain: Option<String>,
}

impl std::fmt::Debug for Tls {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Tls")
            .field("ca", &self.ca.as_ref().map(|_| "PEM"))
            .field("identity", &self.identity.as_ref().map(|_| "PEM (redacted)"))
            .field("domain", &self.domain)
            .finish()
    }
}

/// A channel's settings.
#[derive(Debug, Clone)]
pub struct ChannelOptions {
    /// `http://host:port` (plaintext HTTP/2) or `https://host:port` (TLS).
    pub target: String,
    /// TLS settings; only with `https`. `https` without them uses the system roots.
    pub tls: Option<Tls>,
    /// Limit for establishing a connection (TCP and TLS).
    pub connect_timeout: Duration,
    /// The largest message accepted or sent, in bytes.
    pub max_message_bytes: usize,
    /// How many received messages a stream holds before it stops reading
    /// (HTTP/2 flow control then holds the server back).
    pub stream_buffer: usize,
    /// HTTP/2 flow-control windows: per stream and per connection.
    pub stream_window: u32,
    pub connection_window: u32,
    /// HTTP/2 keepalive pings while connected; none for no pings.
    pub keepalive: Option<Duration>,
    pub user_agent: String,
}

impl ChannelOptions {
    /// The defaults: 10 s to connect, 4 MiB messages, 16 buffered stream
    /// messages, 1 MiB stream window, 4 MiB connection window, no pings.
    pub fn new(target: impl Into<String>) -> Self {
        Self {
            target: target.into(),
            tls: None,
            connect_timeout: Duration::from_secs(10),
            max_message_bytes: 4 * 1024 * 1024,
            stream_buffer: 16,
            stream_window: 1024 * 1024,
            connection_window: 4 * 1024 * 1024,
            keepalive: None,
            user_agent: format!("okkama-grpc/{}", env!("CARGO_PKG_VERSION")),
        }
    }

    /// The tonic endpoint; validates everything.
    pub(crate) fn endpoint(&self) -> Result<Endpoint, Failure> {
        let uri: Uri = self.target.parse().map_err(|_| Failure::invalid("the target is not a valid URI"))?;
        let secure = match uri.scheme_str() {
            Some("http") => false,
            Some("https") => true,
            _ => return Err(Failure::invalid("the target must start with http:// or https://")),
        };
        let authority = uri.authority().ok_or_else(|| Failure::invalid("the target needs a host"))?;
        if authority.as_str().contains('@') {
            return Err(Failure::invalid("the target must not hold user information"));
        }
        if !matches!(uri.path(), "" | "/") || uri.query().is_some() {
            return Err(Failure::invalid("the target is scheme://host:port, without a path or query"));
        }
        if !secure && self.tls.is_some() {
            return Err(Failure::invalid("TLS settings need an https:// target"));
        }
        if self.max_message_bytes == 0 || self.max_message_bytes > 1 << 30 {
            return Err(Failure::invalid("max_message_bytes must be 1..1073741824"));
        }
        if self.stream_buffer == 0 || self.stream_buffer > 65536 {
            return Err(Failure::invalid("stream_buffer must be 1..65536"));
        }
        if !(65535..=1 << 30).contains(&self.stream_window) || self.connection_window < self.stream_window {
            return Err(Failure::invalid(
                "stream_window must be 65535..1073741824 and connection_window at least as large",
            ));
        }
        if self.connect_timeout.is_zero() {
            return Err(Failure::invalid("connect_timeout must be positive"));
        }
        let mut endpoint = Endpoint::from(uri)
            .user_agent(self.user_agent.clone())
            .map_err(|_| Failure::invalid("the user agent is not a valid header value"))?
            .connect_timeout(self.connect_timeout)
            .initial_stream_window_size(self.stream_window)
            .initial_connection_window_size(self.connection_window)
            .tcp_nodelay(true);
        if let Some(interval) = self.keepalive {
            endpoint = endpoint.http2_keep_alive_interval(interval).keep_alive_timeout(Duration::from_secs(20));
        }
        if secure {
            let tls = self.tls.clone().unwrap_or_default();
            let mut config = ClientTlsConfig::new();
            config = match tls.ca {
                Some(ca) => config.ca_certificate(Certificate::from_pem(ca)),
                None => config.with_native_roots(),
            };
            if let Some((chain, key)) = tls.identity {
                config = config.identity(Identity::from_pem(chain, key));
            }
            if let Some(domain) = tls.domain {
                config = config.domain_name(domain);
            }
            endpoint =
                endpoint.tls_config(config).map_err(|error| Failure::invalid(format!("TLS settings: {error}")))?;
        }
        Ok(endpoint)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn targets_are_checked() {
        for bad in
            ["localhost:50051", "ftp://h:1", "http://user:pw@h:1", "http://h:1/path", "http://h:1/?q=1", "http://"]
        {
            let failure = ChannelOptions::new(bad).endpoint().expect_err(bad);
            assert_eq!(failure.kind, "invalid_options", "{bad}");
            assert!(!failure.message.contains("pw"), "{failure}");
        }
        let _runtime = crate::runtime::runtime().enter();
        assert!(ChannelOptions::new("http://127.0.0.1:50051").endpoint().is_ok());
        assert!(ChannelOptions::new("https://localhost:50051").endpoint().is_ok());
    }

    #[test]
    fn tls_needs_https_and_limits_are_ranges() {
        let mut options = ChannelOptions::new("http://h:1");
        options.tls = Some(Tls::default());
        assert!(options.endpoint().is_err());
        let mut options = ChannelOptions::new("http://h:1");
        options.stream_buffer = 0;
        assert!(options.endpoint().is_err());
        let mut options = ChannelOptions::new("http://h:1");
        options.connection_window = options.stream_window - 1;
        assert!(options.endpoint().is_err());
    }

    #[test]
    fn debug_never_shows_key_material() {
        let tls =
            Tls { ca: Some(b"CA".to_vec()), identity: Some((b"CHAIN".to_vec(), b"SECRET-KEY".to_vec())), domain: None };
        let text = format!("{tls:?}");
        assert!(!text.contains("SECRET-KEY") && !text.contains("CHAIN"), "{text}");
    }
}
