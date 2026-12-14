#[cfg(all(feature = "native-tls", feature = "rustls"))]
compile_error!("features `native-tls` and `rustls` are mutually exclusive — enable only one");

use std::{
    collections::{BTreeMap, HashMap, HashSet},
    fmt::Debug,
    pin::pin,
};

use async_imap::{Session, imap_proto::NameAttribute, types::Uid};
use exn::{OptionExt as _, Result, ResultExt as _, bail};
use futures::TryStreamExt as _;
use rust_i18n::t;
use secrecy::ExposeSecret as _;
use tokio::net::TcpStream;

use crate::libs::{
    auth::{AuthMethod, CramMd5Auth, PlainAuth, ScramAuth, XOAuth2Auth},
    base_config::BaseConfig,
    config::Config,
    filter::Filter,
    mode::Mode,
};

/// Marker trait for streams usable with async-imap.
pub trait AsyncStream: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin + Send + Debug {}
impl<T: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin + Send + Debug> AsyncStream for T {}

/// Boxed async stream type alias.
pub type ImapStream = Box<dyn AsyncStream>;

#[derive(Debug, derive_more::Display)]
/// Error type for IMAP operations.
pub enum ImapError {
    #[display("{}", t!("error.imap.logout"))]
    Logout,
    #[display("{}", t!("error.imap.no_server"))]
    NoServer,
    #[display("{}", t!("error.shared.connect"))]
    ConnectBase,
    #[display("{}", t!("error.imap.connect", server = server, port = port))]
    Connect { server: String, port: u16 },
    #[display("{}", t!("error.imap.tls_setup"))]
    TlsSetup,
    #[display("{}", t!("error.imap.greeting"))]
    Greeting,
    #[display("{}", t!("error.imap.no_username"))]
    NoUsername,
    #[display("{}", t!("error.imap.password"))]
    Password,
    #[display("{}", t!("error.imap.login", method = method))]
    Login { method: &'static str },
    #[display("{}", t!("error.imap.scram_session", method = method))]
    ScramSession { method: &'static str },
    #[display("{}", t!("error.imap.oauth2_token"))]
    OAuth2Token,
    #[display("{}", t!("error.shared.imap_no_uid_plus"))]
    UidPlus,
    #[display("{}", t!("error.imap.imap_capabilities"))]
    ImapCapabilities,
    #[display("{}", t!("error.imap.imap_select", mailbox = mailbox : {:?}))]
    ImapSelect { mailbox: String },
    #[display("{}", t!("error.imap.uid_validity_changed", mailbox = mailbox : {:?}))]
    UidValidityChanged { mailbox: String },
    #[display("{}", t!("error.imap.uid_store"))]
    UidStore,
    #[display("{}", t!("error.imap.stream"))]
    Stream,
    #[display("{}", t!("error.imap.uid_expunge"))]
    UidExpunge,
    #[display("{}", t!("error.imap.imap_list", filter = filter))]
    ImapList { filter: String },
    #[display("{}", t!("error.imap.imap_list_empty", filter = filter))]
    ImapListEmpty { filter: String },
    #[display("{}", t!("error.imap.greeting_starttls"))]
    #[cfg(feature = "__tls")]
    GreetingStarttls,
    #[display("{}", t!("error.imap.wrap_tls"))]
    #[cfg(feature = "__tls")]
    WrapTls,
    #[display("{}", t!("error.imap.start_tls"))]
    #[cfg(feature = "__tls")]
    StartTls,
    #[display("{}", t!("error.imap.native_tls_connector"))]
    #[cfg(feature = "native-tls")]
    NativeTlsConnector,
    #[display("{}", t!("error.imap.tls_handshake", server = server))]
    #[cfg(feature = "__tls")]
    TlsHandshake { server: String },
    #[display("{}", t!("error.imap.load_native_certs", errors = errors : {:?}))]
    #[cfg(feature = "rustls")]
    LoadNativeCerts {
        errors: Vec<rustls_native_certs::Error>,
    },
    #[display("{}", t!("error.imap.loading_native_certs"))]
    #[cfg(feature = "rustls")]
    LoadingNativeCerts,
    #[display("{}", t!("error.imap.add_certs"))]
    #[cfg(feature = "rustls")]
    AddCerts,
    #[display("{}", t!("error.imap.tls_config"))]
    #[cfg(feature = "rustls")]
    TlsConfig,
    #[cfg(feature = "rustls")]
    #[display("{}", t!("error.imap.rustls_invalid_server", server = server : {:?}))]
    RustlsInvalidServer { server: String },
}
// #[display()]
impl std::error::Error for ImapError {}

/// Wraps an async-imap Session with connection state and filter configuration.
#[derive(Debug)]
pub struct Imap<T>
where
    T: Clone + Debug,
{
    /// The underlying async-imap session.
    pub session: Session<ImapStream>,

    /// Optional command-specific extra data from configuration.
    extra: Option<T>,

    /// Optional list of filters to apply when listing mailboxes.
    filters: Option<Vec<Filter<T>>>,

    /// Cache of the capabilities that the session already fetched. It avoids redundant round trips.
    cached_capabilities: HashMap<String, bool>,

    /// Whether the code closed the session explicitly.
    closed: bool,
}

impl<T> Drop for Imap<T>
where
    T: Clone + Debug,
{
    #[cfg_attr(feature = "tracing", tracing::instrument(level = "trace", skip(self)))]
    fn drop(&mut self) {
        if !self.closed {
            #[cfg(feature = "tracing")]
            tracing::warn!(
                "Imap dropped without explicit close(); connection torn down by TCP RST"
            );
        }
    }
}

impl<T> Imap<T>
where
    T: Clone + Debug + Send + Sync,
{
    #[cfg_attr(
        feature = "tracing",
        tracing::instrument(level = "trace", skip(self), err(level = "debug"))
    )]
    /// Explicitly close the IMAP session by sending LOGOUT.
    ///
    /// # Errors
    /// Returns an error if the LOGOUT command fails.
    pub async fn close(mut self) -> Result<(), ImapError> {
        self.closed = true;
        self.session.logout().await.or_raise(|| ImapError::Logout)
    }

    /// Connect and log in to the IMAP server that `base` describes.
    ///
    /// # Errors
    /// Returns an error if the connection, TLS setup, or login fails.
    #[cfg_attr(
        feature = "tracing",
        tracing::instrument(level = "trace", skip(base), ret, err(level = "info"))
    )]
    pub async fn connect_base(base: &BaseConfig) -> Result<Self, ImapError> {
        #[cfg(feature = "tracing")]
        tracing::trace!(?base);

        let server = base.server.as_ref().ok_or_raise(|| ImapError::NoServer)?;

        let port = base.port.unwrap_or(143);
        let mode = base.mode.clone().unwrap_or_default();

        let tcp = TcpStream::connect((server.as_str(), port))
            .await
            .or_raise(|| ImapError::Connect {
                server: server.clone(),
                port,
            })?;

        let (stream, greeting_consumed): (ImapStream, bool) =
            build_stream(tcp, &mode, server, port)
                .await
                .or_raise(|| ImapError::TlsSetup)?;

        let mut client = async_imap::Client::new(stream);

        if !greeting_consumed {
            client
                .read_response()
                .await
                .or_raise(|| ImapError::Greeting)?;
        }

        let username = base
            .username
            .as_ref()
            .ok_or_raise(|| ImapError::NoUsername)?;

        let method = base.auth.unwrap_or_default();
        // The secret leaves its `SecretString` only here, where the auth mechanisms need a `String`
        let password = || {
            base.password()
                .map(|secret| secret.expose_secret().to_owned())
                .or_raise(|| ImapError::Password)
        };

        let session = match method {
            AuthMethod::Login => client
                .login(username, password()?)
                .await
                .map_err(|(err, _client)| err)
                .or_raise(|| ImapError::Login { method: "LOGIN" })?,
            AuthMethod::Plain => {
                let auth = PlainAuth {
                    user: username.clone(),
                    password: password()?,
                };
                authenticate(client, "PLAIN", auth).await?
            },
            AuthMethod::CramMd5 => {
                let auth = CramMd5Auth {
                    user: username.clone(),
                    password: password()?,
                };
                authenticate(client, "CRAM-MD5", auth).await?
            },
            AuthMethod::ScramSha1 | AuthMethod::ScramSha256 => {
                let mech = if matches!(method, AuthMethod::ScramSha1) {
                    "SCRAM-SHA-1"
                } else {
                    "SCRAM-SHA-256"
                };
                let auth = ScramAuth::new(mech.as_bytes(), username.clone(), password()?)
                    .or_raise(|| ImapError::ScramSession { method: mech })?;
                authenticate(client, mech, auth).await?
            },
            AuthMethod::XOAuth2 => {
                let auth = XOAuth2Auth {
                    user: username.clone(),
                    token: base
                        .oauth2_token()
                        .map(|secret| secret.expose_secret().to_owned())
                        .or_raise(|| ImapError::OAuth2Token)?,
                };
                authenticate(client, "XOAUTH2", auth).await?
            },
        };

        let mut ret = Self {
            session,
            extra: None,
            filters: None,
            cached_capabilities: HashMap::new(),
            closed: false,
        };

        if !ret.has_capability("UIDPLUS").await? {
            bail!(ImapError::UidPlus);
        }

        Ok(ret)
    }

    #[cfg_attr(
        feature = "tracing",
        tracing::instrument(level = "trace", skip(base, port), ret, err(level = "debug"))
    )]
    /// Test-only: connect to a specific port in plaintext mode (no TLS).
    /// Use it to connect to a mock IMAP server.
    #[cfg(test)]
    pub async fn connect_base_on_port(base: &BaseConfig, port: u16) -> Result<Self, ImapError> {
        let mut test_base = base.clone();
        test_base.port = Some(port);
        test_base.mode = Some(Mode::Plaintext);
        Self::connect_base(&test_base).await
    }

    /// Connect to the server and log in with the given credentials.
    ///
    /// # Errors
    /// Many errors can happen
    #[cfg_attr(
        feature = "tracing",
        tracing::instrument(level = "trace", skip(config), ret, err(level = "info"))
    )]
    pub async fn connect(config: &Config<T>) -> Result<Self, ImapError> {
        let mut ret = Self::connect_base(&config.base)
            .await
            .or_raise(|| ImapError::ConnectBase)?;

        ret.extra.clone_from(&config.extra);
        ret.filters.clone_from(&config.filters);

        Ok(ret)
    }

    /// Check if the IMAP server has a capability.
    ///
    /// # Errors
    /// Imap errors can happen
    #[cfg_attr(
        feature = "tracing",
        tracing::instrument(level = "trace", skip(self), ret, err(level = "info"))
    )]
    pub async fn has_capability<S: AsRef<str> + Debug>(
        &mut self,
        cap: S,
    ) -> Result<bool, ImapError> {
        if let Some(&cached_result) = self.cached_capabilities.get(cap.as_ref()) {
            return Ok(cached_result);
        }

        let has_capability = self
            .session
            .capabilities()
            .await
            .or_raise(|| ImapError::ImapCapabilities)?
            .has_str(cap.as_ref());

        self.cached_capabilities
            .insert(cap.as_ref().to_owned(), has_capability);

        Ok(has_capability)
    }

    /// Flag the given UID sequence of the selected mailbox as `\Deleted`.
    async fn flag_deleted(&mut self, sequence: &str) -> Result<(), ImapError> {
        let mut stream = self
            .session
            .uid_store(sequence, "+FLAGS (\\Deleted)")
            .await
            .or_raise(|| ImapError::UidStore)?;
        while stream
            .try_next()
            .await
            .or_raise(|| ImapError::Stream)?
            .is_some()
        {}
        Ok(())
    }

    /// Flag the given UID sequence of the selected mailbox as `\Deleted`, then
    /// expunge only these messages with `UID EXPUNGE`.
    ///
    /// The function does not use `CLOSE` or `EXPUNGE`. They also remove the
    /// messages that the user flagged as `\Deleted` and that this tool did not select.
    ///
    /// # Errors
    /// Imap errors can happen
    #[cfg_attr(
        feature = "tracing",
        tracing::instrument(level = "trace", skip(self), err(level = "info"))
    )]
    pub async fn remove_uids(&mut self, sequence: &str) -> Result<(), ImapError> {
        self.flag_deleted(sequence).await?;

        // The expunge stream is not `Unpin`, so pin it to call `try_next`
        let mut stream = pin!(
            self.session
                .uid_expunge(sequence)
                .await
                .or_raise(|| ImapError::UidExpunge)?
        );
        while stream
            .try_next()
            .await
            .or_raise(|| ImapError::Stream)?
            .is_some()
        {}
        Ok(())
    }

    /// Select a mailbox for writing, and check that it is still the mailbox that
    /// the code examined before.
    ///
    /// The commands find UIDs in a read-only `EXAMINE`, and change the messages
    /// after a second `SELECT`. If the server gives the mailbox another
    /// `UIDVALIDITY` in between (for example, the mailbox was deleted and created
    /// again), the UIDs now point to other messages. `expected` is the
    /// `UIDVALIDITY` of the `EXAMINE` response.
    ///
    /// # Errors
    /// Returns [`ImapError::UidValidityChanged`] if the `UIDVALIDITY` is different.
    /// Other imap errors can happen.
    #[cfg_attr(
        feature = "tracing",
        tracing::instrument(level = "trace", skip(self), err(level = "info"))
    )]
    pub async fn select_checked(
        &mut self,
        mailbox: &str,
        expected: Option<u32>,
    ) -> Result<(), ImapError> {
        let selected = self
            .session
            .select(mailbox)
            .await
            .or_raise(|| ImapError::ImapSelect {
                mailbox: mailbox.to_owned(),
            })?;

        if selected.uid_validity != expected {
            bail!(ImapError::UidValidityChanged {
                mailbox: mailbox.to_owned(),
            });
        }
        Ok(())
    }

    /// Select a mailbox, then remove the given UID sequence from it.
    /// `uid_validity` is the `UIDVALIDITY` of the earlier `EXAMINE`, see
    /// [`Self::select_checked`].
    ///
    /// # Errors
    /// Imap errors can happen
    #[cfg_attr(
        feature = "tracing",
        tracing::instrument(level = "trace", skip(self), err(level = "info"))
    )]
    pub async fn delete_uids(
        &mut self,
        mailbox: &str,
        uid_validity: Option<u32>,
        sequence: &str,
    ) -> Result<(), ImapError> {
        self.select_checked(mailbox, uid_validity).await?;

        self.remove_uids(sequence).await
    }

    /// Get a list of mailboxes for the given filters. It returns a `BTreeMap`, so
    /// the list is sorted and stable.
    ///
    /// A map lets more specific filters overwrite the generic filters at the
    /// beginning of the configuration.
    ///
    /// # Errors
    /// Many errors can happen
    #[cfg_attr(
        feature = "tracing",
        tracing::instrument(level = "trace", skip(self), ret, err(level = "info"))
    )]
    pub async fn list(&mut self) -> Result<BTreeMap<String, Option<T>>, ImapError> {
        let mut mailboxes: BTreeMap<String, Option<T>> = BTreeMap::new();

        for filter in self
            .filters
            .clone()
            .unwrap_or_else(|| vec![Filter::default()])
        {
            let mut found = false;

            let names: Vec<_> = {
                let stream = self
                    .session
                    .list(filter.reference.as_deref(), filter.pattern.as_deref())
                    .await
                    .or_raise(|| ImapError::ImapList {
                        filter: format!("{filter:?}"),
                    })?;
                stream.try_collect().await.or_raise(|| ImapError::Stream)?
            };

            for mailbox in names
                .iter()
                .filter(|mbx| !mbx.attributes().contains(&NameAttribute::NoSelect))
                .filter(|mbx| {
                    filter
                        .include_re
                        .as_ref()
                        .is_none_or(|re| re.is_match(mbx.name()))
                })
                .filter(|mbx| {
                    filter
                        .exclude_re
                        .as_ref()
                        .is_none_or(|re| !re.is_match(mbx.name()))
                })
            {
                found = true;
                mailboxes.insert(
                    mailbox.name().to_owned(),
                    filter.extra.clone().or_else(|| self.extra.clone()),
                );
            }

            if !found {
                bail!(ImapError::ImapListEmpty {
                    filter: format!("{filter:?}")
                });
            }
        }

        Ok(mailboxes)
    }
}

/// Run a SASL `AUTHENTICATE` exchange with `method` as the mechanism name.
async fn authenticate<A: async_imap::Authenticator>(
    client: async_imap::Client<ImapStream>,
    method: &'static str,
    auth: A,
) -> Result<Session<ImapStream>, ImapError> {
    client
        .authenticate(method, auth)
        .await
        .map_err(|(err, _client)| err)
        .or_raise(|| ImapError::Login { method })
}

#[cfg_attr(
    feature = "tracing",
    tracing::instrument(
        level = "trace",
        skip(tcp, mode, server, port),
        ret,
        err(level = "debug")
    )
)]
/// Wrap a raw `TcpStream` in the right TLS layer, or leave it as is for plaintext.
/// Return the opaque `ImapStream` and whether the code already consumed the server greeting.
#[cfg_attr(
    not(any(feature = "__tls", feature = "tracing")),
    expect(clippy::unused_async, reason = "only needed when using tls")
)]
async fn build_stream(
    tcp: TcpStream,
    mode: &Mode,
    #[cfg_attr(
        not(feature = "__tls"),
        expect(unused_variables, reason = "only needed when using tls")
    )]
    server: &str,
    #[cfg_attr(
        not(feature = "__tls"),
        expect(unused_variables, reason = "only needed when using tls")
    )]
    port: u16,
) -> Result<(ImapStream, bool), ImapError> {
    match *mode {
        Mode::Plaintext => Ok((Box::new(tcp), false)),
        #[cfg(feature = "__tls")]
        Mode::Tls => implicit_tls(tcp, server).await,
        #[cfg(feature = "__tls")]
        Mode::StartTls => starttls(tcp, server, false).await,
        #[cfg(feature = "__tls")]
        Mode::AutoTls | Mode::Auto if port == 993 => implicit_tls(tcp, server).await,
        #[cfg(feature = "__tls")]
        Mode::AutoTls => starttls(tcp, server, false).await,
        #[cfg(feature = "__tls")]
        Mode::Auto => starttls(tcp, server, true).await,
        #[cfg(not(feature = "__tls"))]
        Mode::AutoTls | Mode::Auto => Ok((Box::new(tcp), false)),
    }
}

/// TLS from the first byte. The code must still read the server greeting.
#[cfg(feature = "__tls")]
async fn implicit_tls(tcp: TcpStream, server: &str) -> Result<(ImapStream, bool), ImapError> {
    let tls = wrap_tls(tcp, server)
        .await
        .or_raise(|| ImapError::WrapTls)?;
    Ok((tls, false))
}

/// Read the greeting, then upgrade with STARTTLS. When `optional`, a server
/// that refuses STARTTLS gets a plaintext connection instead of an error.
/// The function always consumes the greeting.
#[cfg(feature = "__tls")]
async fn starttls(
    tcp: TcpStream,
    server: &str,
    optional: bool,
) -> Result<(ImapStream, bool), ImapError> {
    let mut plain_client = async_imap::Client::new(tcp);
    plain_client.read_response().await.or_raise(|| {
        if optional {
            ImapError::Greeting
        } else {
            ImapError::GreetingStarttls
        }
    })?;
    let starttls = plain_client
        .run_command_and_check_ok("STARTTLS", None)
        .await;
    if optional && starttls.is_err() {
        return Ok((Box::new(plain_client.into_inner()), true));
    }
    starttls.or_raise(|| ImapError::StartTls)?;
    let tls = wrap_tls(plain_client.into_inner(), server)
        .await
        .or_raise(|| ImapError::WrapTls)?;
    Ok((tls, true))
}

#[cfg_attr(
    feature = "tracing",
    tracing::instrument(level = "trace", skip(tcp, server), ret, err(level = "debug"))
)]
/// Wrap a `TcpStream` in a TLS layer using the OpenSSL backend.
#[cfg(feature = "native-tls")]
async fn wrap_tls(tcp: TcpStream, server: &str) -> Result<ImapStream, ImapError> {
    let connector = native_tls::TlsConnector::new().or_raise(|| ImapError::NativeTlsConnector)?;
    let connector = tokio_native_tls::TlsConnector::from(connector);
    let tls = connector
        .connect(server, tcp)
        .await
        .or_raise(|| ImapError::TlsHandshake {
            server: server.to_owned(),
        })?;
    Ok(Box::new(tls))
}

#[cfg_attr(
    feature = "tracing",
    tracing::instrument(level = "trace", skip(tcp, server), ret, err(level = "debug"))
)]
/// Wrap a `TcpStream` in a TLS layer using the rustls backend.
#[cfg(feature = "rustls")]
async fn wrap_tls(tcp: TcpStream, server: &str) -> Result<ImapStream, ImapError> {
    use std::sync::Arc;

    use tokio_rustls::rustls;

    let cert_result = rustls_native_certs::load_native_certs();
    if !cert_result.errors.is_empty() {
        return Err(ImapError::LoadNativeCerts {
            errors: cert_result.errors,
        })
        .or_raise(|| ImapError::LoadingNativeCerts);
    }
    let mut roots = rustls::RootCertStore::empty();
    for cert in cert_result.certs {
        roots.add(cert).or_raise(|| ImapError::AddCerts)?;
    }
    let config = rustls::ClientConfig::builder_with_provider(Arc::new(
        rustls::crypto::aws_lc_rs::default_provider(),
    ))
    .with_safe_default_protocol_versions()
    .or_raise(|| ImapError::TlsConfig)?
    .with_root_certificates(roots)
    .with_no_client_auth();
    let connector = tokio_rustls::TlsConnector::from(Arc::new(config));
    let dns = rustls::pki_types::ServerName::try_from(server.to_owned()).or_raise(|| {
        ImapError::RustlsInvalidServer {
            server: server.to_owned(),
        }
    })?;
    let tls = connector
        .connect(dns, tcp)
        .await
        .or_raise(|| ImapError::TlsHandshake {
            server: server.to_owned(),
        })?;
    Ok(Box::new(tls))
}

/// Convert a set of `Uid`s into a collapsed IMAP sequence string.
///
/// For example, `{1, 2, 3, 7, 8}` becomes `"1:3,7:8"`.
#[cfg_attr(
    feature = "tracing",
    tracing::instrument(level = "trace", skip(ids), ret)
)]
pub fn ids_list_to_collapsed_sequence(ids: &HashSet<Uid>) -> String {
    #[cfg(feature = "tracing")]
    tracing::trace!(?ids);

    debug_assert!(!ids.is_empty(), "ids must not be empty");

    let mut sorted_ids: Vec<Uid> = ids.iter().copied().collect();
    sorted_ids.sort_unstable();

    // Merge consecutive ids into inclusive (start, end) ranges
    let mut ranges: Vec<(Uid, Uid)> = Vec::new();
    for id in sorted_ids {
        match ranges.last_mut() {
            Some(&mut (_, ref mut end)) if id == end.saturating_add(1) => *end = id,
            _ => ranges.push((id, id)),
        }
    }

    ranges
        .iter()
        .map(|&(s, e)| {
            if s == e {
                s.to_string()
            } else {
                format!("{s}:{e}")
            }
        })
        .collect::<Vec<_>>()
        .join(",")
}

#[cfg(test)]
mod tests {
    #![expect(clippy::expect_used, reason = "tests")]

    use std::collections::HashSet;

    use async_imap::types::Uid;

    use super::{Imap, ImapError, ids_list_to_collapsed_sequence};
    use crate::test_helpers::{MockExchange, MockServer, test_base};

    /// Run `select_checked` against a mock server whose SELECT answers with `server_validity`.
    async fn select_checked_with(
        server_validity: u32,
        expected: Option<u32>,
    ) -> exn::Result<(), ImapError> {
        let server = MockServer::start(&[], vec![MockExchange::ok("SELECT \"INBOX\"", vec![
            "* 1 EXISTS\r\n".into(),
            format!("* OK [UIDVALIDITY {server_validity}] UIDs valid\r\n"),
        ])])
        .await;
        let mut imap: Imap<()> = Imap::connect_base_on_port(&test_base(), server.port)
            .await
            .expect("connect");
        let result = imap.select_checked("INBOX", expected).await;
        let _ = imap.close().await;
        server.join().await;
        result
    }

    #[tokio::test]
    async fn select_checked_same_uid_validity() {
        let result = select_checked_with(7, Some(7)).await;
        assert!(result.is_ok(), "expected Ok, got: {result:?}");
    }

    #[tokio::test]
    async fn select_checked_changed_uid_validity() {
        let result = select_checked_with(8, Some(7)).await;
        let err = result.expect_err("a changed UIDVALIDITY must be an error");
        assert!(
            matches!(*err, ImapError::UidValidityChanged { .. }),
            "unexpected error: {err:?}"
        );
    }

    #[cfg_attr(not(debug_assertions), ignore = "testing debug_assert!")]
    #[test]
    #[should_panic(expected = "ids must not be empty")]
    fn empty_set() {
        let ids: HashSet<Uid> = HashSet::new();
        ids_list_to_collapsed_sequence(&ids);
    }

    #[test]
    fn single_id() {
        let mut ids = HashSet::new();
        ids.insert(5);
        assert_eq!(ids_list_to_collapsed_sequence(&ids), "5");
    }

    #[test]
    fn continuous_range() {
        let ids: HashSet<_> = [1, 2, 3, 4, 5].iter().copied().collect();
        assert_eq!(ids_list_to_collapsed_sequence(&ids), "1:5");
    }

    #[test]
    fn multiple_disjoint_ranges() {
        let ids: HashSet<_> = [1, 2, 3, 7, 8, 10, 11].iter().copied().collect();
        assert_eq!(ids_list_to_collapsed_sequence(&ids), "1:3,7:8,10:11");
    }

    #[test]
    fn mixed_ranges_and_single_ids() {
        let ids: HashSet<_> = [1, 3, 4, 6, 7, 10, 12].iter().copied().collect();
        assert_eq!(ids_list_to_collapsed_sequence(&ids), "1,3:4,6:7,10,12");
    }

    #[test]
    fn unsorted_input() {
        let ids: HashSet<_> = [10, 1, 4, 5, 12, 6, 22, 23, 24, 31]
            .iter()
            .copied()
            .collect();
        assert_eq!(ids_list_to_collapsed_sequence(&ids), "1,4:6,10,12,22:24,31");
    }
}
