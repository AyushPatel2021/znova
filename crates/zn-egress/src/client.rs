//! [`Egress`]: the one way out. Every request and every redirect hop is admitted by its destination,
//! resolved once, checked address by address, connected to a checked address and logged by origin.

use std::fmt;
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::{Duration, Instant};

use rustls::ClientConfig;
use tokio::net::TcpStream;

use crate::destination::Destination;
use crate::error::EgressError;
use crate::exchange::{self, Answer};
use crate::limits::Limits;
use crate::redirect::{Hop, is_redirect};
use crate::request::Request;
use crate::resolve::{self, Resolve, SystemResolver};
use crate::response::Response;
use crate::target::{Host, Scheme, Target};
use crate::tls;

/// The outbound HTTP client. Cheap to clone; build one per process.
#[derive(Clone)]
pub struct Egress {
    tls: Arc<ClientConfig>,
    resolver: Arc<dyn Resolve>,
}

impl fmt::Debug for Egress {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Egress").finish_non_exhaustive()
    }
}

/// A TCP connection opened by [`Egress::connect_checked`] to an address that passed the checks.
#[derive(Debug)]
pub struct Connected {
    stream: TcpStream,
    peer: SocketAddr,
    host: String,
}

impl Connected {
    /// The checked address the connection goes to.
    #[must_use]
    pub fn peer(&self) -> SocketAddr {
        self.peer
    }

    /// The host as given (lower case), for the TLS name check of a protocol that starts TLS itself.
    #[must_use]
    pub fn host(&self) -> &str {
        &self.host
    }

    #[must_use]
    pub fn into_stream(self) -> TcpStream {
        self.stream
    }
}

impl Egress {
    /// A client that verifies public certificates against the system's root certificates and resolves
    /// names with the operating system's resolver. It reads no proxy setting from the environment.
    ///
    /// # Errors
    ///
    /// `ZN-G820` when the system's root certificates cannot be loaded.
    pub fn new() -> Result<Self, EgressError> {
        Ok(Self {
            tls: tls::system()?,
            resolver: Arc::new(SystemResolver),
        })
    }

    /// Uses another resolver. Its answers are checked like the system's, so it cannot widen what a
    /// public request reaches.
    #[must_use]
    pub fn with_resolver(mut self, resolver: Arc<dyn Resolve>) -> Self {
        self.resolver = resolver;
        self
    }

    /// Sends a request and reads the whole response within the request's [`Limits`], following at
    /// most their number of redirects, each checked as a new request.
    ///
    /// # Errors
    ///
    /// A `ZN-G8xx` error; see [`EgressError`]. Nothing is sent when [`EgressError::is_refusal`].
    pub async fn send(&self, request: Request) -> Result<Response, EgressError> {
        request.limits.check()?;
        let target = Target::parse(&request.url)?;
        let origin = target.origin.to_string();
        let limits = request.limits;
        let first = Hop {
            target,
            destination: request.destination,
            method: request.method,
            headers: request.headers,
            body: request.body,
        };
        if let Ok(result) =
            tokio::time::timeout(limits.total_timeout(), self.follow(first, &limits)).await
        {
            return result;
        }
        tracing::warn!(target: "zn_egress", origin = %origin, code = "ZN-G813", "egress failed");
        Err(EgressError::TotalTimeout { origin })
    }

    async fn follow(&self, mut hop: Hop, limits: &Limits) -> Result<Response, EgressError> {
        let mut redirects = 0;
        loop {
            let follow = limits.redirect_limit() > 0;
            let answer = self.logged(&hop, limits, follow).await?;
            if !(follow && is_redirect(answer.status)) {
                return Ok(Response {
                    status: answer.status,
                    headers: answer.headers,
                    body: answer.body,
                    origin: hop.target.origin.to_string(),
                    redirects,
                });
            }
            if redirects == limits.redirect_limit() {
                return Err(EgressError::TooManyRedirects {
                    origin: hop.target.origin.to_string(),
                    limit: limits.redirect_limit(),
                });
            }
            hop = hop.redirected(answer.status, answer.location())?;
            redirects += 1;
        }
    }

    /// One hop, logged by origin, status, bytes and time; never the path, query or headers.
    async fn logged(
        &self,
        hop: &Hop,
        limits: &Limits,
        follow: bool,
    ) -> Result<Answer, EgressError> {
        let started = Instant::now();
        let origin = hop.target.origin.to_string();
        let result = self.hop(hop, limits, follow, &origin).await;
        let ms = millis(started.elapsed());
        match &result {
            Ok(answer) => tracing::info!(
                target: "zn_egress",
                origin = %origin,
                destination = hop.destination.label(),
                status = answer.status,
                bytes = answer.body.len(),
                ms,
                "egress"
            ),
            Err(e) => tracing::warn!(
                target: "zn_egress",
                origin = %origin,
                destination = hop.destination.label(),
                code = e.code(),
                ms,
                "egress failed"
            ),
        }
        result
    }

    async fn hop(
        &self,
        hop: &Hop,
        limits: &Limits,
        follow: bool,
        origin: &str,
    ) -> Result<Answer, EgressError> {
        hop.destination.admit(&hop.target)?;
        let request = exchange::build(hop)?;
        let timeout = limits.connect_timeout();
        let connect_timeout = || EgressError::ConnectTimeout {
            origin: origin.to_owned(),
        };
        let to = &hop.target.origin;
        let tcp = self.open(&hop.destination, &to.host, to.port, origin);
        match to.scheme {
            Scheme::Http => {
                // Only an operator origin may be plain http; a token sent over it is readable on
                // the network, so say so (never which header or its value).
                if hop.headers.iter().any(|(_, value)| value.is_sensitive()) {
                    tracing::warn!(
                        target: "zn_egress",
                        origin = %origin,
                        "egress sensitive header over plain http"
                    );
                }
                let io = tokio::time::timeout(timeout, tcp)
                    .await
                    .map_err(|_| connect_timeout())??;
                exchange::exchange(io, request, limits, origin, follow).await
            }
            Scheme::Https => {
                let config = hop.destination.tls().unwrap_or(&self.tls).clone();
                let io = tokio::time::timeout(timeout, async {
                    let stream = tcp.await?;
                    tls::handshake(config, &hop.target.origin, stream).await
                })
                .await
                .map_err(|_| connect_timeout())??;
                exchange::exchange(io, request, limits, origin, follow).await
            }
        }
    }

    /// Resolves once, checks every answer, then connects to the checked addresses in order.
    async fn open(
        &self,
        destination: &Destination,
        host: &Host,
        port: u16,
        origin: &str,
    ) -> Result<TcpStream, EgressError> {
        let addrs = resolve::pinned(self.resolver.as_ref(), host, port, destination).await?;
        let mut last = std::io::ErrorKind::NotFound;
        for addr in addrs {
            match TcpStream::connect(addr).await {
                Ok(stream) => {
                    // Small requests go out at once; the head and body are written in one go anyway.
                    let _ = stream.set_nodelay(true);
                    return Ok(stream);
                }
                Err(e) => last = e.kind(),
            }
        }
        Err(EgressError::Connect {
            origin: origin.to_owned(),
            kind: last,
        })
    }

    /// Opens a TCP connection for a protocol other than HTTP (SMTP): the same destination rules, the
    /// same single resolution and address checks. An operator destination accepts only its own host
    /// and port; the scheme of its endpoint is not used.
    ///
    /// # Errors
    ///
    /// `ZN-G801` for an invalid host or port 0, `ZN-G818` for an operator host or port other than its
    /// endpoint's, `ZN-G803`, `ZN-G804`, `ZN-G805`, or `ZN-G806` after `timeout`.
    pub async fn connect_checked(
        &self,
        destination: &Destination,
        host: &str,
        port: u16,
        timeout: Duration,
    ) -> Result<Connected, EgressError> {
        let host = Host::parse(host)?;
        if port == 0 {
            return Err(EgressError::InvalidUrl(crate::error::UrlProblem::Port));
        }
        let origin = format!("tcp://{host}:{port}");
        if let Destination::Operator(op) = destination {
            let endpoint = op.origin_ref();
            if endpoint.host != host || endpoint.port != port {
                return Err(EgressError::OutsideOperator {
                    origin,
                    endpoint: op.origin(),
                });
            }
        }
        let started = Instant::now();
        let result = tokio::time::timeout(timeout, self.open(destination, &host, port, &origin))
            .await
            .unwrap_or_else(|_| {
                Err(EgressError::ConnectTimeout {
                    origin: origin.clone(),
                })
            });
        let ms = millis(started.elapsed());
        match result {
            Ok(stream) => {
                let peer = stream.peer_addr().map_err(|e| EgressError::Connect {
                    origin: origin.clone(),
                    kind: e.kind(),
                })?;
                tracing::info!(target: "zn_egress", origin = %origin, destination = destination.label(), ms, "egress connect");
                let host = match host {
                    Host::Name(name) => name,
                    Host::Ip(ip) => ip.to_string(),
                };
                Ok(Connected { stream, peer, host })
            }
            Err(e) => {
                tracing::warn!(target: "zn_egress", origin = %origin, destination = destination.label(), code = e.code(), ms, "egress connect failed");
                Err(e)
            }
        }
    }
}

fn millis(d: Duration) -> u64 {
    u64::try_from(d.as_millis()).unwrap_or(u64::MAX)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn millis_saturates() {
        assert_eq!(millis(Duration::from_millis(1500)), 1500);
        assert_eq!(millis(Duration::MAX), u64::MAX);
    }

    #[test]
    fn debug_shows_nothing_inside() {
        let egress = Egress::new().unwrap();
        assert_eq!(format!("{egress:?}"), "Egress { .. }");
    }
}
