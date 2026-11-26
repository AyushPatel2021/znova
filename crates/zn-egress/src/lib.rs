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

pub use client::{Connected, Egress};
pub use destination::{Destination, Operator};
pub use error::{EgressError, RedirectProblem, UrlProblem};
pub use limits::{Limits, MAX_BODY, MAX_REDIRECTS};
pub use request::{HeaderValue, Method, Request};
pub use resolve::{Answers, Resolve, SystemResolver};
pub use response::Response;
