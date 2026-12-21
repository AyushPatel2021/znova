//! The only outbound network path (CLAUDE.md rule 12, docs/decisions.md "Egress").
//!
//! - [`Egress::send`] sends an HTTP request to a [`Destination`]: [`Destination::Public`] (a URL from a
//!   tenant, a module or a user) is HTTPS only, resolved once, refused when any DNS answer falls in a
//!   blocked range ([`ranges`]), and connected to a checked address with the certificate verified for
//!   the name; [`Destination::Operator`] is an endpoint from the deployment's configuration and may be
//!   private.
//! - Redirects are followed by hand, at most three, each checked as a new request; sensitive headers
//!   never follow a redirect to another origin.
//! - Every request has connect, read and total timeouts, a response size cap and an allowed content
//!   type list ([`Limits`]). No proxy is read from the environment.
//! - [`Egress::connect_checked`] opens a checked TCP connection for other protocols (SMTP).
//! - Logs carry the origin, status, bytes and time of each hop; never a path, query string, header or
//!   body.
//! - Shared bounds ([`Settings`]): resolver slots with a share per [`Tenant`] and a failed-name
//!   cache, requests in flight per tenant and per origin, response body bytes in flight per tenant,
//!   and a circuit breaker per origin; [`Egress::stats`] reports them. A public destination that is
//!   blocked, unknown, refusing or silent answers one `ZN-G821` that names nothing.
//! - [`Egress::with_blocked`] adds the deployment's own blocked ranges.
//! - [`HeaderValue::secret`] attaches a stored [`Secret`], opened per hop and only for its bound
//!   origins, a redirect included; [`SecretStats`] counts opens and refusals.
//! - [`Request::body_from`] sends a body read from a [`BodySource`] (a spool file) as it goes, never
//!   held in memory, its length checked; [`Egress::stream`] hands a response body out chunk by chunk
//!   ([`Streamed`]) within one window of the body budget, each chunk under the read timeout.

mod body;
mod client;
mod destination;
mod error;
mod exchange;
mod limits;
pub mod ranges;
mod redirect;
mod request;
mod resolve;
mod response;
mod target;
mod tls;
// ── shares, breaker, failed names, settings | audit2 E2, E3 ──
mod breaker;
mod budget;
mod negative;
mod settings;
// ── stored secrets | decisions 7.6 slice 2 ──
mod secret;
// ── streaming | decisions 7.8 "Egress streaming" ──
mod source;
mod stream;

pub use client::{Connected, Egress};
pub use destination::{Destination, Operator};
pub use error::{EgressError, RedirectProblem, UrlProblem};
pub use limits::{Limits, MAX_BODY, MAX_REDIRECTS};
pub use request::{HeaderValue, Method, Request};
pub use resolve::{Answers, Resolve, SystemResolver};
pub use response::Response;
// ── audit2 E1-E4, E6 ──
pub use breaker::BreakerStats;
pub use client::EgressStats;
pub use error::{Bound, CidrProblem, RedirectRefusal};
pub use negative::NegativeStats;
pub use request::{Caller, Tenant};
pub use secret::{Opened, PLACEHOLDER, Refused, Secret, SecretStats};
pub use settings::Settings;
pub use zn_fair::FairStats;
// ── streaming | decisions 7.8 "Egress streaming" ──
pub use error::{LengthProblem, SourceProblem};
pub use source::{BodySource, Opening, SourceReader};
pub use stream::Streamed;
