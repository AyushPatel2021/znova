//! [`Egress`]: the one way out. Every request and every redirect hop is admitted by its destination,
//! takes its fair shares (a request slot for its tenant, a slot for each origin, body bytes while a
//! body is read), passes its origin's circuit breaker, is resolved once, checked address by address,
//! connected to a checked address and logged by origin. A public destination that cannot be reached
//! answers one error that names nothing (`ZN-G821`); the cause goes to the operator's log.

use std::fmt;
use std::net::SocketAddr;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use rustls::ClientConfig;
use tokio::net::TcpStream;
use zn_fair::FairStats;

use crate::breaker::{Breaker, BreakerStats, Pass};
use crate::budget::{Budget, Key};
use crate::destination::Destination;
use crate::error::EgressError;
use crate::exchange::{self, Answer, Built, Bytes, Content, Exchange, Mode};
use crate::limits::Limits;
use crate::negative::NegativeStats;
use crate::ranges::Extra;
use crate::redirect::{Hop, is_redirect};
use crate::request::{Request, Tenant};
use crate::resolve::{Resolve, Resolver, SystemResolver};
use crate::response::Response;
use crate::secret::{SecretMeter, SecretStats};
use crate::settings::Settings;
use crate::stream::{Log, Streamed};
use crate::target::{Host, Scheme, Target};
use crate::tls;

/// The outbound HTTP client. Cheap to clone (clones share every budget); build one per process.
#[derive(Clone)]
pub struct Egress {
    tls: Arc<ClientConfig>,
    resolver: Arc<Resolver>,
    budget: Arc<Budget>,
    breaker: Arc<Breaker>,
    settings: Arc<Settings>,
    /// Opens and refusals of stored secrets.
    secrets: Arc<SecretMeter>,
}

impl fmt::Debug for Egress {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Egress").finish_non_exhaustive()
    }
}

/// What the budgets, the failed-name cache and the breakers of an [`Egress`] are doing (rule 20).
/// Body bytes count in KiB.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct EgressStats {
    pub resolver: FairStats,
    pub failed_names: NegativeStats,
    pub requests: FairStats,
    pub origins: FairStats,
    pub tenant_origins: FairStats,
    /// Every tenant together at one origin (the origin's slots minus the operator's reserve).
    pub tenants_at_origin: FairStats,
    pub body_kib: FairStats,
    pub breaker: BreakerStats,
    /// Stored secrets opened onto requests and refused, by reason.
    pub secrets: SecretStats,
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
    /// A client with [`Settings::default`] that verifies public certificates against the system's
    /// root certificates and resolves names with the operating system's resolver. It reads no proxy
    /// setting from the environment.
    ///
    /// # Errors
    ///
    /// `ZN-G820` when the system's root certificates cannot be loaded.
    pub fn new() -> Result<Self, EgressError> {
        Self::with_settings(Settings::default())
    }

    /// A client like [`Egress::new`] with the deployment's settings.
    ///
    /// # Errors
    ///
    /// `ZN-G819` naming a setting out of range, `ZN-G820` as [`Egress::new`].
    pub fn with_settings(settings: Settings) -> Result<Self, EgressError> {
        settings.check()?;
        Ok(Self {
            tls: tls::system()?,
            resolver: Arc::new(Resolver::new(
                Arc::new(SystemResolver),
                &settings,
                Arc::default(),
            )?),
            budget: Arc::new(Budget::new(&settings)?),
            breaker: Arc::new(Breaker::new(
                settings.breaker_failures,
                settings.breaker_cooldown,
                settings.breaker_entries,
            )),
            settings: Arc::new(settings),
            secrets: Arc::default(),
        })
    }

    /// Uses another resolver, with the same slots and an empty failed-name cache. Its answers are
    /// checked like the system's, so it cannot widen what a public request reaches.
    #[must_use]
    pub fn with_resolver(mut self, resolver: Arc<dyn Resolve>) -> Self {
        self.resolver = Arc::new(self.resolver.with(resolver, &self.settings));
        self
    }

    /// Sends a request and reads the whole response within the request's [`Limits`], following at
    /// most their number of redirects, each checked as a new request.
    ///
    /// # Errors
    ///
    /// A `ZN-G8xx` error; see [`EgressError`]. Nothing is sent when [`EgressError::is_refusal`]. A
    /// public destination that is blocked, does not resolve, refuses or does not answer in time is
    /// `ZN-G821` whatever the cause.
    pub async fn send(&self, request: Request) -> Result<Response, EgressError> {
        let result = self.sent(request, Mode::Whole).await;
        if let Err(e) = &result {
            self.secrets.refused(e);
        }
        let last = result?;
        let Content::Whole(body) = last.answer.body else {
            // A whole read always answers whole bytes; a stream here is a bug, not a request's.
            return Err(EgressError::Protocol {
                origin: last.origin,
                detail: "a streamed body on a whole read".to_owned(),
            });
        };
        Ok(Response {
            status: last.answer.status,
            headers: last.answer.headers,
            body,
            origin: last.origin,
            redirects: last.redirects,
        })
    }

    async fn sent(&self, request: Request, mode: Mode) -> Result<Last, EgressError> {
        request.limits.check()?;
        let deadline = tokio::time::Instant::now() + request.limits.total_timeout();
        let target = Target::parse(&request.url)?;
        let origin = target.origin.to_string();
        let limits = request.limits;
        let tenant = request.tenant;
        let slot = self.budget.request(tenant).await.inspect_err(|e| {
            tracing::warn!(
                target: "zn_egress",
                origin = %origin,
                tenant = tenant.map(|t| t.0),
                code = e.code(),
                "egress failed"
            );
        })?;
        // The wait for the slot counts against the total: a request whose deadline passed meanwhile
        // ends here, before a secret is opened or a connection is tried.
        if tokio::time::Instant::now() >= deadline {
            let e = EgressError::TotalTimeout {
                origin: origin.clone(),
            };
            tracing::warn!(
                target: "zn_egress",
                origin = %origin,
                tenant = tenant.map(|t| t.0),
                code = e.code(),
                "egress failed"
            );
            return Err(e);
        }
        let first = Hop {
            target,
            destination: request.destination,
            method: request.method,
            headers: request.headers,
            body: request.body,
            redirects: request.redirects,
        };
        let connecting = AtomicBool::new(false);
        let call = Call {
            tenant,
            connecting: &connecting,
            deadline,
            mode,
        };
        // One clock for the whole request: the deadline was fixed before the wait for its slot,
        // and the hops, the connection's task and a streamed body all end by it.
        if let Ok(result) =
            tokio::time::timeout_at(deadline, self.follow(first, &limits, call)).await
        {
            // A stream keeps the request's slot until its body ends.
            return result.map(|mut last| {
                if let Content::Stream(chunks) = &mut last.answer.body {
                    chunks.held.request = Some(slot);
                }
                last
            });
        }
        // The total timeout cut a public hop while it was still connecting: that says as much as a
        // connect timeout, so it answers like one.
        if connecting.load(Ordering::SeqCst) {
            tracing::warn!(
                target: "zn_egress",
                origin = %origin,
                tenant = tenant.map(|t| t.0),
                code = "ZN-G821",
                cause = "ZN-G813",
                "egress failed"
            );
            return Err(EgressError::Unreachable);
        }
        tracing::warn!(
            target: "zn_egress",
            origin = %origin,
            tenant = tenant.map(|t| t.0),
            code = "ZN-G813",
            "egress failed"
        );
        Err(EgressError::TotalTimeout { origin })
    }

    async fn follow(
        &self,
        mut hop: Hop,
        limits: &Limits,
        call: Call<'_>,
    ) -> Result<Last, EgressError> {
        let tenant = call.tenant;
        let mut redirects = 0;
        let started = Instant::now();
        loop {
            let follow = limits.redirect_limit() > 0;
            let answer = self.logged(&hop, limits, follow, call).await?;
            if !(follow && is_redirect(answer.status)) {
                return Ok(Last {
                    answer,
                    origin: hop.target.origin.to_string(),
                    redirects,
                    destination: hop.destination.label(),
                });
            }
            // A redirect that is not followed is logged like a failed hop (the whole chain's time).
            let origin = hop.target.origin.to_string();
            let destination = hop.destination.clone();
            let refused = |e| {
                let ms = millis(started.elapsed());
                failed(&destination, e, &origin, tenant, ms, "egress failed")
            };
            if redirects == limits.redirect_limit() {
                return Err(refused(EgressError::TooManyRedirects {
                    origin: origin.clone(),
                    limit: limits.redirect_limit(),
                }));
            }
            hop = hop
                .redirected(answer.status, answer.location())
                .map_err(refused)?;
            redirects += 1;
        }
    }

    /// One hop, logged by origin, tenant, status, bytes and time; never the path, query or headers.
    async fn logged(
        &self,
        hop: &Hop,
        limits: &Limits,
        follow: bool,
        call: Call<'_>,
    ) -> Result<Answer, EgressError> {
        let tenant = call.tenant;
        let started = Instant::now();
        let origin = hop.target.origin.to_string();
        let result = self.hop(hop, limits, follow, &origin, call).await;
        let ms = millis(started.elapsed());
        match result {
            Ok(answer) => {
                tracing::info!(
                    target: "zn_egress",
                    origin = %origin,
                    destination = hop.destination.label(),
                    tenant = tenant.map(|t| t.0),
                    status = answer.status,
                    bytes = answer.body.len(),
                    ms,
                    "egress"
                );
                Ok(answer)
            }
            Err(e) => Err(failed(
                &hop.destination,
                e,
                &origin,
                tenant,
                ms,
                "egress failed",
            )),
        }
    }

    async fn hop(
        &self,
        hop: &Hop,
        limits: &Limits,
        follow: bool,
        origin: &str,
        call: Call<'_>,
    ) -> Result<Answer, EgressError> {
        hop.destination.admit(&hop.target)?;
        let mut built = exchange::build(hop)?;
        let pass = self.admit(call.tenant, origin)?;
        let origin_slots = self.budget.origin(call.tenant, origin).await?;
        // Stored secrets are opened only now, right before the connection. A refused open returns
        // here: the pass is dropped unreported (our own refusal never counts against the breaker).
        self.secrets
            .opened(exchange::open_secrets(hop, &mut built.request)?);
        let mut result = self
            .exchange(hop, built, limits, follow, origin, call)
            .await;
        self.report(
            pass,
            result.as_ref().err(),
            &hop.destination,
            limits.connect_timeout(),
        );
        // A stream keeps the hop's origin slots until its body ends.
        if let Ok(Answer {
            body: Content::Stream(chunks),
            ..
        }) = &mut result
        {
            chunks.held.origin = Some(origin_slots);
        }
        result
    }

    /// Connects (TCP, then TLS for https) within the connect timeout and runs the exchange.
    async fn exchange(
        &self,
        hop: &Hop,
        request: Built,
        limits: &Limits,
        follow: bool,
        origin: &str,
        call: Call<'_>,
    ) -> Result<Answer, EgressError> {
        let tenant = call.tenant;
        let timeout = limits.connect_timeout();
        let public = matches!(hop.destination, Destination::Public);
        let connect_timeout = || EgressError::ConnectTimeout {
            origin: origin.to_owned(),
        };
        let to = &hop.target.origin;
        let x = Exchange {
            limits,
            origin,
            follow,
            bytes: Bytes {
                budget: &self.budget,
                tenant,
                window: self.settings.stream_window,
            },
            mode: call.mode,
            deadline: call.deadline,
        };
        // A source body's window is reserved before connecting, so its wait holds no socket.
        let request = exchange::ready(request, &x.bytes).await?;
        call.connecting.store(public, Ordering::SeqCst);
        let tcp = self.open(&hop.destination, &to.host, to.port, origin, tenant);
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
                call.connecting.store(false, Ordering::SeqCst);
                exchange::exchange(io, request, &x).await
            }
            Scheme::Https => {
                let config = hop.destination.tls().unwrap_or(&self.tls).clone();
                let io = tokio::time::timeout(timeout, async {
                    let stream = tcp.await?;
                    tls::handshake(config, &hop.target.origin, stream).await
                })
                .await
                .map_err(|_| connect_timeout())??;
                call.connecting.store(false, Ordering::SeqCst);
                exchange::exchange(io, request, &x).await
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
        tenant: Key,
    ) -> Result<TcpStream, EgressError> {
        let addrs = self
            .resolver
            .pinned(tenant, host, port, destination)
            .await?;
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

    /// Opens a TCP connection for a protocol other than HTTP (SMTP) as the operator's own call: the
    /// same destination rules, the same single resolution and address checks, the origin's breaker.
    /// An operator destination accepts only its own host and port; the scheme of its endpoint is not
    /// used.
    ///
    /// # Errors
    ///
    /// `ZN-G801` for an invalid host or port 0, `ZN-G818` for an operator host or port other than its
    /// endpoint's, `ZN-G803`, `ZN-G804`, `ZN-G805`, or `ZN-G806` after `timeout` (all four are
    /// `ZN-G821` for a public destination), `ZN-G822` without a resolver slot, `ZN-G825` while the
    /// origin's breaker is open.
    pub async fn connect_checked(
        &self,
        destination: &Destination,
        host: &str,
        port: u16,
        timeout: Duration,
    ) -> Result<Connected, EgressError> {
        self.connect(None, destination, host, port, timeout).await
    }

    async fn connect(
        &self,
        tenant: Key,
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
        let result = match self.admit(tenant, &origin) {
            Ok(pass) => {
                let opened = tokio::time::timeout(
                    timeout,
                    self.open(destination, &host, port, &origin, tenant),
                )
                .await
                .unwrap_or_else(|_| {
                    Err(EgressError::ConnectTimeout {
                        origin: origin.clone(),
                    })
                })
                .and_then(|stream| {
                    let peer = stream.peer_addr().map_err(|e| EgressError::Connect {
                        origin: origin.clone(),
                        kind: e.kind(),
                    })?;
                    Ok((stream, peer))
                });
                self.report(pass, opened.as_ref().err(), destination, timeout);
                opened
            }
            Err(e) => Err(e),
        };
        let ms = millis(started.elapsed());
        match result {
            Ok((stream, peer)) => {
                tracing::info!(target: "zn_egress", origin = %origin, destination = destination.label(), tenant = tenant.map(|t| t.0), ms, "egress connect");
                let host = match host {
                    Host::Name(name) => name,
                    Host::Ip(ip) => ip.to_string(),
                };
                Ok(Connected { stream, peer, host })
            }
            Err(e) => Err(failed(
                destination,
                e,
                &origin,
                tenant,
                ms,
                "egress connect failed",
            )),
        }
    }

    /// The caller's breaker for `origin`: leave to call it, or `ZN-G825` while it is open.
    fn admit(&self, tenant: Key, origin: &str) -> Result<Pass<'_>, EgressError> {
        self.breaker
            .admit(&breaker_key(tenant, origin))
            .ok_or_else(|| EgressError::BreakerOpen {
                origin: origin.to_owned(),
            })
    }

    /// Tells the caller's breaker how a call went (see [`counts_against`]).
    fn report(
        &self,
        pass: Pass<'_>,
        error: Option<&EgressError>,
        destination: &Destination,
        connect: Duration,
    ) {
        let public = matches!(destination, Destination::Public);
        let floor = self.settings.breaker_connect_floor;
        match error {
            None
            | Some(
                EgressError::TooLarge { .. }
                | EgressError::ContentType { .. }
                | EgressError::Length { .. },
            ) => {
                pass.success();
            }
            Some(e) if counts_against(e, public, connect >= floor) => pass.failure(),
            Some(_) => drop(pass),
        }
    }
}

/// What a call needs past its request: the caller's key, where to say that a public hop is
/// connecting (so a total timeout that cuts it answers like a connect timeout), the total deadline
/// and how the final body is read.
#[derive(Clone, Copy)]
struct Call<'a> {
    tenant: Key,
    connecting: &'a AtomicBool,
    deadline: tokio::time::Instant,
    mode: Mode,
}

/// The final answer of a request, after its redirects.
struct Last {
    answer: Answer,
    origin: String,
    redirects: u8,
    destination: &'static str,
}

/// A breaker is kept per caller and origin, so one tenant's failures never refuse another tenant or
/// the operator.
fn breaker_key(tenant: Key, origin: &str) -> String {
    match tenant {
        Some(t) => format!("{}|{origin}", t.0),
        None => format!("-|{origin}"),
    }
}

/// Whether an error counts against the caller's breaker for the origin. Only failures the caller
/// cannot cause by its path, body or limits count: a refused connection, a TLS failure, and a
/// connect timeout when the request allowed at least the floor. For a public destination every
/// cause hidden behind `ZN-G821` counts alike, so the breaker's `ZN-G825` tells a tenant no more than
/// `ZN-G821` does.
fn counts_against(e: &EgressError, public: bool, above_floor: bool) -> bool {
    if public && e.hidden_from_public() {
        return true;
    }
    match e {
        EgressError::Connect { .. } | EgressError::Tls { .. } => true,
        EgressError::ConnectTimeout { .. } => above_floor,
        _ => false,
    }
}

/// Logs a failed hop or connection for the operator, and gives the caller the error it may see: for a
/// public destination, blocked, unresolvable, refused and timed out are one `ZN-G821` that names
/// nothing; the cause (host, range, kind) is in this log only.
fn failed(
    destination: &Destination,
    e: EgressError,
    origin: &str,
    tenant: Key,
    ms: u64,
    message: &'static str,
) -> EgressError {
    let public = matches!(destination, Destination::Public);
    if public && e.hidden_from_public() {
        tracing::warn!(
            target: "zn_egress",
            origin = %origin,
            destination = destination.label(),
            tenant = tenant.map(|t| t.0),
            code = "ZN-G821",
            cause = e.code(),
            detail = %e,
            ms,
            "{message}"
        );
        return EgressError::Unreachable;
    }
    tracing::warn!(
        target: "zn_egress",
        origin = %origin,
        destination = destination.label(),
        tenant = tenant.map(|t| t.0),
        code = e.code(),
        ms,
        "{message}"
    );
    e
}

fn millis(d: Duration) -> u64 {
    u64::try_from(d.as_millis()).unwrap_or(u64::MAX)
}

// ── tenants, operator ranges and stats | audit2 E2, E3, E6 ──

impl Egress {
    /// Opens a TCP connection like [`Egress::connect_checked`] for `tenant`: its resolver share and
    /// its log lines (an IMAP server a tenant configured).
    ///
    /// # Errors
    ///
    /// As [`Egress::connect_checked`].
    pub async fn connect_checked_for(
        &self,
        tenant: Tenant,
        destination: &Destination,
        host: &str,
        port: u16,
        timeout: Duration,
    ) -> Result<Connected, EgressError> {
        self.connect(Some(tenant), destination, host, port, timeout)
            .await
    }

    /// Adds the deployment's own blocked ranges (`203.0.113.0/24`, `2001:db8:5::/48`: its services
    /// on public addresses), checked for public destinations like the built-in ranges, the IPv4
    /// inside mapped, NAT64 and 6to4 forms included. Replaces ranges given before; at most
    /// [`MAX_BLOCKED`](crate::ranges::MAX_BLOCKED).
    ///
    /// # Errors
    ///
    /// `ZN-G827` for a range that is not `address/prefix`, has a prefix longer than its address or
    /// bits set past the prefix, or for more ranges than the limit.
    pub fn with_blocked(mut self, cidrs: &[&str]) -> Result<Self, EgressError> {
        let extra = Extra::parse(cidrs)?;
        tracing::info!(target: "zn_egress", ranges = extra.len(), "egress operator blocked ranges");
        self.resolver = Arc::new(self.resolver.blocking(Arc::new(extra)));
        Ok(self)
    }

    /// Slots, waits and refusals of every budget, the failed-name cache and the breakers.
    #[must_use]
    pub fn stats(&self) -> EgressStats {
        EgressStats {
            resolver: self.resolver.slots_stats(),
            failed_names: self.resolver.negative_stats(),
            requests: self.budget.requests_stats(),
            origins: self.budget.origins_stats(),
            tenant_origins: self.budget.tenant_origins_stats(),
            tenants_at_origin: self.budget.tenants_at_origin_stats(),
            body_kib: self.budget.bytes_stats(),
            breaker: self.breaker.stats(),
            secrets: self.secrets.stats(),
        }
    }
}

// ── streaming | decisions 7.8 "Egress streaming" ──

impl Egress {
    /// Sends a request like [`Egress::send`] and hands the final response's body out chunk by chunk
    /// ([`Streamed::chunk`]) instead of reading it whole: never held in memory, not capped by
    /// [`Limits::max_body`], one window of the body budget (`Settings::stream_window`) reserved
    /// instead of its length. Every chunk waits at most the read timeout and the whole body must end
    /// by the total timeout. The request keeps its slots until the body ends or the stream is
    /// dropped.
    ///
    /// # Errors
    ///
    /// As [`Egress::send`], up to the response head; `ZN-G829` when a `2xx` answer declares another
    /// length than [`Limits::exact_length`].
    pub async fn stream(&self, request: Request) -> Result<Streamed, EgressError> {
        let started = Instant::now();
        let tenant = request.tenant;
        let result = self.sent(request, Mode::Stream).await;
        if let Err(e) = &result {
            self.secrets.refused(e);
        }
        let last = result?;
        let Content::Stream(chunks) = last.answer.body else {
            // A stream read always answers a stream; a whole body here is a bug, not a request's.
            return Err(EgressError::Protocol {
                origin: last.origin,
                detail: "no body stream".to_owned(),
            });
        };
        let length = chunks.length();
        Ok(Streamed {
            status: last.answer.status,
            headers: last.answer.headers,
            origin: last.origin,
            redirects: last.redirects,
            length,
            chunks,
            log: Log {
                tenant,
                destination: last.destination,
                started,
            },
        })
    }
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

    fn causes() -> Vec<EgressError> {
        vec![
            EgressError::Blocked {
                host: "db.internal".to_owned(),
                cidr: "10.0.0.0/8".to_owned(),
                why: "private network",
            },
            EgressError::Resolve {
                host: "nothing.internal".to_owned(),
                kind: std::io::ErrorKind::NotFound,
            },
            EgressError::Connect {
                origin: "https://93.184.215.14:22".to_owned(),
                kind: std::io::ErrorKind::ConnectionRefused,
            },
            EgressError::ConnectTimeout {
                origin: "https://93.184.215.14:23".to_owned(),
            },
        ]
    }

    /// E1: the four causes a tenant could map the network with read the same, byte for byte, for a
    /// public destination; an operator destination keeps the cause.
    #[test]
    fn public_causes_collapse_to_one_text() {
        let texts: Vec<String> = causes()
            .into_iter()
            .map(|e| {
                failed(
                    &Destination::Public,
                    e,
                    "https://x.test",
                    None,
                    1,
                    "egress failed",
                )
            })
            .map(|e| format!("{e} {e:?} {}", e.code()))
            .collect();
        assert_eq!(
            texts[0],
            "ZN-G821: this address cannot be reached Unreachable ZN-G821"
        );
        assert!(texts.iter().all(|t| *t == texts[0]), "{texts:#?}");
        let op = Destination::Operator(crate::Operator::new("http://db.internal").unwrap());
        let codes: Vec<_> = causes()
            .into_iter()
            .map(|e| failed(&op, e, "http://db.internal", None, 1, "egress failed").code())
            .collect();
        assert_eq!(codes, ["ZN-G803", "ZN-G804", "ZN-G805", "ZN-G806"]);
        // Errors that say nothing about the network pass through for a public destination too.
        let tls = EgressError::Tls {
            origin: "https://x.test".to_owned(),
            detail: "expired".to_owned(),
        };
        assert_eq!(
            failed(
                &Destination::Public,
                tls.clone(),
                "https://x.test",
                None,
                1,
                "m"
            ),
            tls
        );
    }

    #[test]
    fn only_caller_independent_failures_count() {
        let origin = || "https://a.test".to_owned();
        let connect = EgressError::Connect {
            origin: origin(),
            kind: std::io::ErrorKind::ConnectionRefused,
        };
        let timeout = EgressError::ConnectTimeout { origin: origin() };
        let tls = EgressError::Tls {
            origin: origin(),
            detail: "bad".to_owned(),
        };
        for (public, above) in [(false, true), (false, false), (true, true), (true, false)] {
            assert!(counts_against(&connect, public, above));
            assert!(counts_against(&tls, public, above));
        }
        // A connect timeout counts above the floor; for a public destination always, like the
        // other causes behind ZN-G821.
        assert!(counts_against(&timeout, false, true));
        assert!(!counts_against(&timeout, false, false));
        assert!(counts_against(&timeout, true, false));
        for cause in causes() {
            assert!(counts_against(&cause, true, false), "{cause}");
        }
        // Path, body and limit dependent failures never count.
        for e in [
            EgressError::ReadTimeout { origin: origin() },
            EgressError::Protocol {
                origin: origin(),
                detail: "closed".to_owned(),
            },
            EgressError::TotalTimeout { origin: origin() },
            EgressError::Resolve {
                host: "a.test".to_owned(),
                kind: std::io::ErrorKind::NotFound,
            },
            EgressError::ResolverBusy {
                bound: crate::Bound::Total,
            },
        ] {
            assert!(!counts_against(&e, false, true), "{e}");
        }
    }

    #[test]
    fn a_breaker_belongs_to_one_caller_and_origin() {
        assert_eq!(breaker_key(None, "https://a.test"), "-|https://a.test");
        assert_eq!(
            breaker_key(Some(Tenant(7)), "https://a.test"),
            "7|https://a.test"
        );
        let egress = Egress::with_settings(Settings {
            breaker_failures: 1,
            ..Settings::default()
        })
        .unwrap();
        let op = Destination::Public;
        let refused = EgressError::Connect {
            origin: "https://a.test".to_owned(),
            kind: std::io::ErrorKind::ConnectionRefused,
        };
        let pass = egress.admit(Some(Tenant(7)), "https://a.test").unwrap();
        egress.report(pass, Some(&refused), &op, Duration::from_secs(10));
        assert_eq!(
            egress.admit(Some(Tenant(7)), "https://a.test").err(),
            Some(EgressError::BreakerOpen {
                origin: "https://a.test".to_owned()
            })
        );
        // Tenant 8 and the operator still reach the origin; tenant 7 still reaches others.
        assert!(egress.admit(Some(Tenant(8)), "https://a.test").is_ok());
        assert!(egress.admit(None, "https://a.test").is_ok());
        assert!(egress.admit(Some(Tenant(7)), "https://b.test").is_ok());
        // Answers, even refused ones, count for the origin; our own refusals say nothing.
        let pass = egress.admit(Some(Tenant(8)), "https://a.test").unwrap();
        egress.report(
            pass,
            Some(&EgressError::ContentType {
                origin: "https://a.test".to_owned(),
                status: 200,
                found: None,
            }),
            &op,
            Duration::from_secs(10),
        );
        let pass = egress.admit(Some(Tenant(8)), "https://a.test").unwrap();
        egress.report(
            pass,
            Some(&EgressError::ReadTimeout {
                origin: "https://a.test".to_owned(),
            }),
            &op,
            Duration::from_secs(10),
        );
        assert!(egress.admit(Some(Tenant(8)), "https://a.test").is_ok());
        assert_eq!(egress.stats().breaker.trips, 1);
    }

    #[test]
    fn stats_and_settings() {
        let e = Egress::with_settings(Settings {
            resolver_slots: 0,
            ..Settings::default()
        })
        .unwrap_err();
        assert_eq!(e.code(), "ZN-G819");
        let stats = Egress::new().unwrap().stats();
        assert_eq!(stats.resolver.total, 32);
        assert_eq!(stats.requests.total, 256);
        assert_eq!(stats.origins.per_key, 64);
        assert_eq!(stats.body_kib.total, 512 * 1024);
        assert_eq!(stats.body_kib.per_key, 256 * 1024);
        assert_eq!(stats.breaker, BreakerStats::default());
        assert_eq!(stats.failed_names, NegativeStats::default());
        assert_eq!(stats.secrets, SecretStats::default());
    }
}
