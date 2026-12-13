//! Runtime-owned Rithmic login: the server catalog, system discovery, and the
//! single saved login in the native credential vault.
//!
//! The vault is the only credential boundary. Callers hand the user ID and
//! password over once to be signed in and saved; nothing here returns them again.

use crate::{
    MAXIMUM_RITHMIC_SYSTEM_NAME_BYTES, RITHMIC_APPLICATION_NAME, RITHMIC_LOGIN_VAULT_KEY,
    RITHMIC_VAULT_SERVICE, RithmicAgreementDocument, RithmicApplication, RithmicCredentialBytes,
    RithmicCredentialError, RithmicCredentials, RithmicGateway, RithmicLoginRevision,
    RithmicRepositoryConnection, RithmicSession, RithmicSessionError, RithmicSessionLimits,
};
use aeris_observability::diagnostic;
use aeris_platform_runtime::{CredentialVault, NativeCredentialVault};
use aeris_provider_spi::{
    LoginField, LoginFieldKind, LoginFieldValue, LoginSchema, MarketDataUsageCapacity,
    PendingAgreement, ProviderAuthAdapter, ProviderAuthError, ProviderLoginServer,
    SavedProviderLogin,
};
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicBool, Ordering},
};
use zeroize::Zeroizing;

/// Most systems one discovery answer may list for selection.
const MAXIMUM_DISCOVERED_SYSTEMS: usize = 64;

pub const LOGIN_SCHEMA: LoginSchema = LoginSchema {
    fields: &[
        LoginField {
            id: "server",
            kind: LoginFieldKind::Server,
            secret: false,
        },
        LoginField {
            id: "system",
            kind: LoginFieldKind::System,
            secret: false,
        },
        LoginField {
            id: "user",
            kind: LoginFieldKind::UserId,
            secret: false,
        },
        LoginField {
            id: "password",
            kind: LoginFieldKind::Password,
            secret: true,
        },
    ],
    discover_servers: true,
    default_system: Some("Rithmic Paper Trading"),
    helper_hint: Some(
        "Tip: Most futures prop firms (Bulenox, Apex, etc.) use Rithmic Paper Trading with Chicago (core)—not a firm-specific system name. First-time logins must accept Rithmic & CME agreements first.",
    ),
};

/// One Rithmic server (R | Protocol connect point) a login can sign in through.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub struct RithmicServer(RithmicGateway);

impl RithmicServer {
    /// The core Chicago server, where a new login starts.
    pub const CORE: Self = Self(RithmicGateway::Chicago);

    /// Every server, the core Chicago server first.
    pub fn all() -> impl Iterator<Item = Self> {
        RithmicGateway::ALL.into_iter().map(Self)
    }

    /// The name shown when choosing a server.
    #[must_use]
    pub const fn label(self) -> &'static str {
        self.0.label()
    }

    #[must_use]
    pub const fn host(self) -> &'static str {
        self.0.host()
    }

    fn from_id(id: &str) -> Option<Self> {
        Self::all().find(|server| server.host() == id)
    }
}

/// Non-secret description of the saved login. The user ID and password stay
/// in the vault.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RithmicLoginSummary {
    pub server: RithmicServer,
    pub system_name: String,
}

pub struct RithmicLogin {
    pub revision: RithmicLoginRevision,
    discovering: AtomicBool,
    signing_in: AtomicBool,
    /// Ephemeral verified credentials held only while the user reviews and
    /// accepts pending Repository-plant agreements during sign-in.
    pending_agreement_credentials: Mutex<Option<RithmicCredentialBytes>>,
}

impl RithmicLogin {
    #[must_use]
    pub const fn new(revision: RithmicLoginRevision) -> Self {
        Self {
            revision,
            discovering: AtomicBool::new(false),
            signing_in: AtomicBool::new(false),
            pending_agreement_credentials: Mutex::new(None),
        }
    }

    fn clear_pending_credentials(&self) {
        *self
            .pending_agreement_credentials
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = None;
    }

    fn store_pending_credentials(&self, credentials: RithmicCredentialBytes) {
        *self
            .pending_agreement_credentials
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(credentials);
    }

    fn load_agreement_credentials(
        &self,
        vault: &impl CredentialVault,
    ) -> Result<(RithmicCredentialBytes, bool), ProviderAuthError> {
        let pending = self
            .pending_agreement_credentials
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .as_ref()
            .and_then(|bytes| RithmicCredentialBytes::try_copy_from_vault(bytes.as_bytes()).ok());
        if let Some(credentials) = pending {
            return Ok((credentials, true));
        }
        let Some(stored) = vault.load(RITHMIC_LOGIN_VAULT_KEY).map_err(|_| {
            ProviderAuthError::VaultUnavailable("Saved Rithmic login could not be loaded")
        })?
        else {
            return Err(ProviderAuthError::NoSavedCredentials);
        };
        let stored = Zeroizing::new(stored);
        let copied = RithmicCredentialBytes::try_copy_from_vault(&stored).map_err(|_| {
            ProviderAuthError::VaultUnavailable("Saved Rithmic login is unreadable; save it again")
        })?;
        Ok((copied, false))
    }

    fn discover_rithmic_systems(
        &self,
        server: RithmicServer,
        stop: Arc<AtomicBool>,
    ) -> Result<Vec<String>, ProviderAuthError> {
        self.discovering
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .map_err(|_| {
                ProviderAuthError::InProgress("Rithmic system discovery is already running")
            })?;
        let result =
            RithmicSession::discover_systems(server.0, RithmicSessionLimits::default(), Some(stop));
        self.discovering.store(false, Ordering::Release);
        result.map(selectable_systems).map_err(|error| {
            ProviderAuthError::Rejected(format!("Rithmic system discovery failed: {error}"))
        })
    }
}

impl ProviderAuthAdapter for RithmicLogin {
    fn servers(&self) -> Vec<ProviderLoginServer> {
        RithmicServer::all()
            .map(|server| ProviderLoginServer {
                id: server.host(),
                label: server.label(),
            })
            .collect()
    }

    fn discover_servers(
        &self,
        server_id: &str,
        stop: Arc<AtomicBool>,
    ) -> Result<Vec<String>, ProviderAuthError> {
        let server = RithmicServer::from_id(server_id).ok_or(ProviderAuthError::UnknownServer)?;
        self.discover_rithmic_systems(server, stop)
    }

    fn saved_login(&self) -> Result<Option<SavedProviderLogin>, ProviderAuthError> {
        saved_with_vault(&native_vault()?)
    }

    fn sign_in(
        &self,
        fields: &[LoginFieldValue<'_>],
        stop: Arc<AtomicBool>,
    ) -> Result<(), ProviderAuthError> {
        self.signing_in
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .map_err(|_| ProviderAuthError::InProgress("A Rithmic sign-in is already running"))?;
        let result = self.sign_in_inner(fields, stop);
        self.signing_in.store(false, Ordering::Release);
        result?;
        self.revision.advance();
        Ok(())
    }

    fn forget_login(&self) -> Result<(), ProviderAuthError> {
        self.clear_pending_credentials();
        forget_with_vault(&native_vault()?)?;
        self.revision.advance();
        Ok(())
    }

    fn pending_agreements(
        &self,
        stop: Arc<AtomicBool>,
    ) -> Result<Vec<PendingAgreement>, ProviderAuthError> {
        self.signing_in
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .map_err(|_| ProviderAuthError::InProgress("A Rithmic sign-in is already running"))?;
        let result = self.pending_agreements_inner(stop);
        self.signing_in.store(false, Ordering::Release);
        result
    }

    fn accept_agreement(
        &self,
        agreement_id: &str,
        usage_capacity: Option<MarketDataUsageCapacity>,
        stop: Arc<AtomicBool>,
    ) -> Result<Vec<PendingAgreement>, ProviderAuthError> {
        if agreement_id.trim().is_empty() {
            return Err(ProviderAuthError::InvalidFields(
                "Agreement identifier is required",
            ));
        }
        self.signing_in
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .map_err(|_| ProviderAuthError::InProgress("A Rithmic sign-in is already running"))?;
        let result = self.accept_agreement_inner(agreement_id, usage_capacity, stop);
        self.signing_in.store(false, Ordering::Release);
        result
    }

    fn cancel_pending_agreements(&self) {
        self.clear_pending_credentials();
    }

    fn detected_feed_level(&self) -> Option<aeris_provider_spi::ProviderFeedLevel> {
        self.revision.detected_feed_level()
    }
}

impl RithmicLogin {
    fn sign_in_inner(
        &self,
        fields: &[LoginFieldValue<'_>],
        stop: Arc<AtomicBool>,
    ) -> Result<(), ProviderAuthError> {
        let vault = native_vault()?;
        let credentials = credentials_from_fields(fields)?;
        let encoded = RithmicCredentialBytes::try_encode(credentials).map_err(login_field_error)?;
        match fetch_pending_agreements(credentials, Arc::clone(&stop)) {
            Ok(agreements) if !agreements.is_empty() => {
                self.store_pending_credentials(encoded);
                return Err(ProviderAuthError::AgreementRequired(agreements));
            }
            Ok(_) => {
                self.clear_pending_credentials();
            }
            Err(
                error @ (RithmicSessionError::LoginRejected
                | RithmicSessionError::RequestRejected
                | RithmicSessionError::RequestNotPermitted),
            ) => {
                diagnostic!(
                    "Aeris Rithmic repository agreement check was not accepted ({error}); continuing to ticker sign-in"
                );
            }
            Err(error) => {
                return Err(ProviderAuthError::Rejected(sign_in_error(
                    error,
                    credentials,
                )));
            }
        }
        sign_in_with_vault(fields, &vault, |credentials| sign_in(credentials, stop))
    }

    fn pending_agreements_inner(
        &self,
        stop: Arc<AtomicBool>,
    ) -> Result<Vec<PendingAgreement>, ProviderAuthError> {
        let vault = native_vault()?;
        let (encoded, from_pending) = self.load_agreement_credentials(&vault)?;
        let credentials = encoded.credentials().map_err(|_| {
            ProviderAuthError::VaultUnavailable("Saved Rithmic login is unreadable; save it again")
        })?;
        let agreements =
            fetch_pending_agreements(credentials, Arc::clone(&stop)).map_err(|error| {
                ProviderAuthError::Rejected(agreement_check_error(error, credentials))
            })?;
        if agreements.is_empty() && from_pending {
            self.finalize_pending_sign_in(&vault, &encoded, stop)?;
        }
        Ok(agreements)
    }

    fn accept_agreement_inner(
        &self,
        agreement_id: &str,
        usage_capacity: Option<MarketDataUsageCapacity>,
        stop: Arc<AtomicBool>,
    ) -> Result<Vec<PendingAgreement>, ProviderAuthError> {
        let vault = native_vault()?;
        let (encoded, from_pending) = self.load_agreement_credentials(&vault)?;
        let credentials = encoded.credentials().map_err(|_| {
            ProviderAuthError::VaultUnavailable("Saved Rithmic login is unreadable; save it again")
        })?;
        let remaining = accept_on_repository_plant(
            credentials,
            agreement_id,
            usage_capacity,
            Arc::clone(&stop),
        )?;
        if remaining.is_empty() {
            if from_pending {
                self.finalize_pending_sign_in(&vault, &encoded, stop)?;
            } else {
                // Reconnect active market and broker plants so newly unlocked
                // exchange entitlements take effect immediately.
                self.revision.advance();
            }
        }
        Ok(remaining)
    }

    fn finalize_pending_sign_in(
        &self,
        vault: &impl CredentialVault,
        encoded: &RithmicCredentialBytes,
        stop: Arc<AtomicBool>,
    ) -> Result<(), ProviderAuthError> {
        let credentials = encoded.credentials().map_err(|_| {
            ProviderAuthError::VaultUnavailable("Saved Rithmic login is unreadable; save it again")
        })?;
        sign_in(credentials, stop)
            .map_err(|error| ProviderAuthError::Rejected(sign_in_error(error, credentials)))?;
        vault
            .store(RITHMIC_LOGIN_VAULT_KEY, encoded.as_bytes())
            .map_err(|_| {
                ProviderAuthError::VaultUnavailable(
                    "Rithmic login could not be saved to protected storage",
                )
            })?;
        self.clear_pending_credentials();
        self.revision.advance();
        Ok(())
    }
}

impl From<RithmicLoginSummary> for SavedProviderLogin {
    fn from(summary: RithmicLoginSummary) -> Self {
        Self {
            server_id: summary.server.host().to_string(),
            server_label: summary.server.label().to_string(),
            system_name: summary.system_name,
        }
    }
}

fn credentials_from_fields<'a>(
    fields: &'a [LoginFieldValue<'a>],
) -> Result<RithmicCredentials<'a>, ProviderAuthError> {
    if fields.len() != LOGIN_SCHEMA.fields.len()
        || fields
            .iter()
            .zip(LOGIN_SCHEMA.fields)
            .any(|(given, required)| given.id != required.id)
    {
        return Err(ProviderAuthError::InvalidFields(
            "Invalid provider login fields",
        ));
    }
    let server = RithmicServer::from_id(fields[0].value).ok_or(ProviderAuthError::UnknownServer)?;
    Ok(RithmicCredentials {
        gateway: server.0,
        system_name: fields[1].value,
        user: fields[2].value,
        password: fields[3].value,
    })
}

fn sign_in_with_vault(
    fields: &[LoginFieldValue<'_>],
    vault: &impl CredentialVault,
    sign_in: impl FnOnce(RithmicCredentials<'_>) -> Result<(), RithmicSessionError>,
) -> Result<(), ProviderAuthError> {
    save_signed_in_login(vault, credentials_from_fields(fields)?, sign_in)
}

fn forget_with_vault(vault: &impl CredentialVault) -> Result<(), ProviderAuthError> {
    vault.delete(RITHMIC_LOGIN_VAULT_KEY).map_err(|_| {
        ProviderAuthError::VaultUnavailable("Saved Rithmic login could not be deleted")
    })
}

fn saved_with_vault(
    vault: &impl CredentialVault,
) -> Result<Option<SavedProviderLogin>, ProviderAuthError> {
    load_summary(vault).map(|summary| summary.map(SavedProviderLogin::from))
}

fn native_vault() -> Result<NativeCredentialVault, ProviderAuthError> {
    NativeCredentialVault::new(RITHMIC_VAULT_SERVICE).map_err(|_| {
        ProviderAuthError::VaultUnavailable("Protected credential storage is unavailable")
    })
}

fn selectable_systems(names: Vec<String>) -> Vec<String> {
    let mut systems = Vec::new();
    for name in names {
        if systems.len() == MAXIMUM_DISCOVERED_SYSTEMS {
            break;
        }
        let selectable = !name.trim().is_empty()
            && name.len() <= MAXIMUM_RITHMIC_SYSTEM_NAME_BYTES
            && !name.chars().any(char::is_control);
        if selectable && !systems.contains(&name) {
            systems.push(name);
        }
    }
    systems
}

/// Validates the fields, signs in with them, and stores only a login the
/// sign-in accepted.
fn save_signed_in_login(
    vault: &impl CredentialVault,
    credentials: RithmicCredentials<'_>,
    sign_in: impl FnOnce(RithmicCredentials<'_>) -> Result<(), RithmicSessionError>,
) -> Result<(), ProviderAuthError> {
    let encoded = RithmicCredentialBytes::try_encode(credentials).map_err(login_field_error)?;
    sign_in(credentials)
        .map_err(|error| ProviderAuthError::Rejected(sign_in_error(error, credentials)))?;
    vault
        .store(RITHMIC_LOGIN_VAULT_KEY, encoded.as_bytes())
        .map_err(|_| {
            ProviderAuthError::VaultUnavailable(
                "Rithmic login could not be saved to protected storage",
            )
        })
}

/// Logs in to the ticker plant, the one live market data uses, and logs out.
fn sign_in(
    credentials: RithmicCredentials<'_>,
    stop: Arc<AtomicBool>,
) -> Result<(), RithmicSessionError> {
    let connection = RithmicSession::discover_and_login(
        credentials,
        RithmicApplication {
            name: RITHMIC_APPLICATION_NAME,
            version: env!("CARGO_PKG_VERSION"),
        },
        RithmicSessionLimits::default(),
        Some(stop),
    )?;
    // Rithmic accepted the login; a logout that does not finish cleanly
    // leaves nothing to save differently.
    if let Err(error) = connection.close() {
        diagnostic!("Aeris Rithmic sign-in check did not log out cleanly: {error}");
    }
    Ok(())
}

fn open_repository_connection(
    credentials: RithmicCredentials<'_>,
    stop: Arc<AtomicBool>,
) -> Result<RithmicRepositoryConnection, RithmicSessionError> {
    RithmicSession::discover_and_login_repository(
        credentials,
        RithmicApplication {
            name: RITHMIC_APPLICATION_NAME,
            version: env!("CARGO_PKG_VERSION"),
        },
        RithmicSessionLimits::default(),
        Some(stop),
    )
}

fn close_repository_connection(connection: RithmicRepositoryConnection) {
    if let Err(error) = connection.close() {
        diagnostic!("Aeris Rithmic repository session did not log out cleanly: {error}");
    }
}

fn load_documents_on_repository(
    connection: &mut RithmicRepositoryConnection,
) -> Result<Vec<RithmicAgreementDocument>, RithmicSessionError> {
    let summaries = connection.list_unaccepted_agreements()?;
    let mut documents = Vec::with_capacity(summaries.len());
    for summary in &summaries {
        documents.push(connection.show_agreement(summary)?);
    }
    Ok(documents)
}

fn fetch_pending_agreements(
    credentials: RithmicCredentials<'_>,
    stop: Arc<AtomicBool>,
) -> Result<Vec<PendingAgreement>, RithmicSessionError> {
    let mut connection = open_repository_connection(credentials, stop)?;
    let documents = load_documents_on_repository(&mut connection);
    close_repository_connection(connection);
    Ok(documents?
        .into_iter()
        .map(RithmicAgreementDocument::into_pending_agreement)
        .collect())
}

fn accept_on_repository_plant(
    credentials: RithmicCredentials<'_>,
    agreement_id: &str,
    usage_capacity: Option<MarketDataUsageCapacity>,
    stop: Arc<AtomicBool>,
) -> Result<Vec<PendingAgreement>, ProviderAuthError> {
    let mut connection = open_repository_connection(credentials, stop)
        .map_err(|error| ProviderAuthError::Rejected(agreement_check_error(error, credentials)))?;
    let outcome = (|| -> Result<Vec<PendingAgreement>, ProviderAuthError> {
        let summaries = connection.list_unaccepted_agreements().map_err(|error| {
            ProviderAuthError::Rejected(agreement_check_error(error, credentials))
        })?;
        if let Some(summary) = summaries
            .iter()
            .find(|item| item.agreement_id == agreement_id)
        {
            let document = connection.show_agreement(summary).map_err(|error| {
                ProviderAuthError::Rejected(agreement_check_error(error, credentials))
            })?;
            if document.requires_usage_capacity() && usage_capacity.is_none() {
                return Err(ProviderAuthError::InvalidFields(
                    "Choose Non-Professional or Professional market data status before accepting",
                ));
            }
            submit_agreement_acceptance(&mut connection, &document, usage_capacity).map_err(
                |error| ProviderAuthError::Rejected(agreement_check_error(error, credentials)),
            )?;
        }
        let remaining = load_documents_on_repository(&mut connection).map_err(|error| {
            ProviderAuthError::Rejected(agreement_check_error(error, credentials))
        })?;
        Ok(remaining
            .into_iter()
            .map(RithmicAgreementDocument::into_pending_agreement)
            .collect())
    })();
    close_repository_connection(connection);
    outcome
}

fn submit_agreement_acceptance(
    connection: &mut RithmicRepositoryConnection,
    document: &RithmicAgreementDocument,
    usage_capacity: Option<MarketDataUsageCapacity>,
) -> Result<(), RithmicSessionError> {
    match connection.accept_agreement(&document.id, usage_capacity) {
        Ok(()) => {
            if document.is_self_certification()
                && let Some(capacity) = usage_capacity
                && let Err(error) =
                    connection.set_market_data_self_cert_status(&document.id, capacity)
            {
                diagnostic!(
                    "Aeris Rithmic self-certification follow-up after accept_agreement returned {error}"
                );
            }
            Ok(())
        }
        Err(RithmicSessionError::RequestRejected)
            if document.is_self_certification() && usage_capacity.is_some() =>
        {
            if let Some(capacity) = usage_capacity {
                connection.set_market_data_self_cert_status(&document.id, capacity)
            } else {
                Err(RithmicSessionError::RequestRejected)
            }
        }
        Err(error) => Err(error),
    }
}

fn agreement_check_error(
    error: RithmicSessionError,
    credentials: RithmicCredentials<'_>,
) -> String {
    let system = credentials.system_name;
    match error {
        RithmicSessionError::RequestRejected | RithmicSessionError::RequestNotPermitted => format!(
            "Rithmic did not permit agreement lookup on {system}. You can review agreements in R|Trader Web."
        ),
        RithmicSessionError::LoginRejected => format!(
            "Rithmic refused repository-plant access for {system}. You can review agreements in R|Trader Web."
        ),
        RithmicSessionError::Deadline | RithmicSessionError::Transport => {
            "Rithmic stopped answering while checking agreements. Try again.".to_string()
        }
        other => format!("Could not check Rithmic agreements: {other}."),
    }
}

fn sign_in_error(error: RithmicSessionError, credentials: RithmicCredentials<'_>) -> String {
    let server = RithmicServer(credentials.gateway);
    let (label, host, system) = (server.label(), server.host(), credentials.system_name);
    match error {
        RithmicSessionError::LoginRejected => format!(
            "Rithmic refused this login for {system}. Check the user ID, password and system. \
             If they are right, the account needs a paid market-data subscription and Aeris \
             enabled by its broker or prop firm."
        ),
        RithmicSessionError::ConcurrentLogin | RithmicSessionError::ForcedLogout => format!(
            "Rithmic refused or ended this login for {system} because this account is already \
             signed in elsewhere. Close the other session and try again."
        ),
        RithmicSessionError::AgreementRequired => {
            format!("Rithmic requires accepting pending agreements for {system} before connecting.")
        }
        RithmicSessionError::SystemUnavailable => {
            format!("The {label} server does not offer {system}. Choose another system.")
        }
        RithmicSessionError::Resolve => {
            format!("Could not find the Rithmic server {host}. Check the internet connection.")
        }
        RithmicSessionError::Connect
        | RithmicSessionError::Tls
        | RithmicSessionError::Handshake => format!(
            "Could not connect to the Rithmic server {host}. Check the internet connection \
             and firewall."
        ),
        RithmicSessionError::Deadline
        | RithmicSessionError::Transport
        | RithmicSessionError::DiscoveryClose => {
            format!("The {label} server stopped answering during sign-in. Try again.")
        }
        RithmicSessionError::Cancelled => "Sign-in stopped because Aeris is closing.".to_string(),
        RithmicSessionError::KitUnavailable
        | RithmicSessionError::InvalidEndpoint
        | RithmicSessionError::InvalidLimits
        | RithmicSessionError::RequestInFlight
        | RithmicSessionError::RequestNotPermitted
        | RithmicSessionError::RequestRejected
        | RithmicSessionError::UnexpectedMessage
        | RithmicSessionError::Protocol
        | RithmicSessionError::DiscoveryRejected
        | RithmicSessionError::SchemaMismatch => format!("Rithmic sign-in failed: {error}."),
    }
}

fn load_summary(
    vault: &impl CredentialVault,
) -> Result<Option<RithmicLoginSummary>, ProviderAuthError> {
    let Some(stored) = vault.load(RITHMIC_LOGIN_VAULT_KEY).map_err(|_| {
        ProviderAuthError::VaultUnavailable("Saved Rithmic login could not be loaded")
    })?
    else {
        return Ok(None);
    };
    let stored = Zeroizing::new(stored);
    let copied = RithmicCredentialBytes::try_copy_from_vault(&stored).map_err(|_| {
        ProviderAuthError::VaultUnavailable("Saved Rithmic login is unreadable; save it again")
    })?;
    let credentials = copied.credentials().map_err(|_| {
        ProviderAuthError::VaultUnavailable("Saved Rithmic login is unreadable; save it again")
    })?;
    Ok(Some(RithmicLoginSummary {
        server: RithmicServer(credentials.gateway),
        system_name: credentials.system_name.to_string(),
    }))
}

const fn login_field_error(error: RithmicCredentialError) -> ProviderAuthError {
    ProviderAuthError::InvalidFields(match error {
        RithmicCredentialError::SystemEmpty => "Choose a Rithmic system",
        RithmicCredentialError::UserEmpty => "Enter the Rithmic user ID",
        RithmicCredentialError::PasswordEmpty => "Enter the Rithmic password",
        RithmicCredentialError::SystemTooLong { .. }
        | RithmicCredentialError::SystemInvalidUtf8
        | RithmicCredentialError::SystemControlCharacter => "The Rithmic system name is invalid",
        RithmicCredentialError::UserTooLong { .. }
        | RithmicCredentialError::UserInvalidUtf8
        | RithmicCredentialError::UserControlCharacter => "The Rithmic user ID is invalid",
        RithmicCredentialError::PasswordTooLong { .. }
        | RithmicCredentialError::PasswordInvalidUtf8
        | RithmicCredentialError::PasswordControlCharacter => "The Rithmic password is invalid",
        RithmicCredentialError::BlobTooLarge { .. }
        | RithmicCredentialError::Truncated
        | RithmicCredentialError::UnsupportedVersion
        | RithmicCredentialError::UnknownGateway
        | RithmicCredentialError::LengthMismatch => "The Rithmic login is invalid",
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;
    use std::sync::Mutex;

    #[derive(Default)]
    struct MemoryVault(Mutex<BTreeMap<String, Vec<u8>>>);

    impl CredentialVault for MemoryVault {
        type Error = ();
        fn store(&self, key: &str, bytes: &[u8]) -> Result<(), ()> {
            assert_eq!(key, RITHMIC_LOGIN_VAULT_KEY);
            self.0
                .lock()
                .expect("unpoisoned test lock")
                .insert(key.to_string(), bytes.to_vec());
            Ok(())
        }
        fn load(&self, key: &str) -> Result<Option<Vec<u8>>, ()> {
            assert_eq!(key, RITHMIC_LOGIN_VAULT_KEY);
            Ok(self
                .0
                .lock()
                .expect("unpoisoned test lock")
                .get(key)
                .cloned())
        }
        fn delete(&self, key: &str) -> Result<(), ()> {
            assert_eq!(key, RITHMIC_LOGIN_VAULT_KEY);
            self.0.lock().expect("unpoisoned test lock").remove(key);
            Ok(())
        }
    }

    #[test]
    fn neutral_login_writes_only_the_provider_vault_entry() {
        let vault = MemoryVault::default();
        vault
            .0
            .lock()
            .expect("unpoisoned test lock")
            .insert("other-provider".into(), b"untouched".to_vec());
        let fields = [
            LoginFieldValue {
                id: "server",
                value: chicago().host(),
            },
            LoginFieldValue {
                id: "system",
                value: "Rithmic Paper Trading",
            },
            LoginFieldValue {
                id: "user",
                value: "fixture-user",
            },
            LoginFieldValue {
                id: "password",
                value: "fixture-password",
            },
        ];
        sign_in_with_vault(&fields, &vault, |_| Ok(())).expect("sign_in_with_vault should succeed");
        assert_eq!(vault.0.lock().expect("unpoisoned test lock").len(), 2);
        assert_eq!(
            vault
                .0
                .lock()
                .expect("unpoisoned test lock")
                .get("other-provider")
                .expect("expected entry"),
            b"untouched"
        );
        let summary = saved_with_vault(&vault)
            .expect("saved_with_vault should succeed")
            .expect("saved_with_vault should be present");
        assert_eq!(summary.server_id, chicago().host());
        assert_eq!(summary.server_label, chicago().label());
        assert_eq!(summary.system_name, "Rithmic Paper Trading");
        let summary_text = format!("{summary:?}");
        assert!(!summary_text.contains("fixture-user"));
        assert!(!summary_text.contains("fixture-password"));
        forget_with_vault(&vault).expect("forget_with_vault should succeed");
        assert_eq!(vault.0.lock().expect("unpoisoned test lock").len(), 1);
        assert_eq!(
            vault
                .0
                .lock()
                .expect("unpoisoned test lock")
                .get("other-provider")
                .expect("expected entry"),
            b"untouched"
        );
        assert_eq!(saved_with_vault(&vault), Ok(None));
    }

    fn chicago() -> RithmicServer {
        RithmicServer::all()
            .find(|server| server.host() == "rprotocol.rithmic.com")
            .expect("Chicago server is listed")
    }

    fn login<'a>(system_name: &'a str, user: &'a str, password: &'a str) -> RithmicCredentials<'a> {
        RithmicCredentials {
            gateway: chicago().0,
            system_name,
            user,
            password,
        }
    }

    #[test]
    fn saved_login_summary_names_server_and_system_but_never_credentials() {
        let vault = MemoryVault::default();
        assert_eq!(load_summary(&vault), Ok(None));
        save_signed_in_login(
            &vault,
            login("Rithmic Paper Trading", "fixture-user", "fixture-password"),
            |_| Ok(()),
        )
        .expect("login saves");
        let summary = load_summary(&vault)
            .expect("summary loads")
            .expect("login is saved");
        assert_eq!(summary.server, chicago());
        assert_eq!(summary.system_name, "Rithmic Paper Trading");
        let debug = format!("{summary:?}");
        assert!(!debug.contains("fixture-user"));
        assert!(!debug.contains("fixture-password"));
    }

    #[test]
    fn invalid_login_fields_are_rejected_before_signing_in_or_storage() {
        let vault = MemoryVault::default();
        for (system, user, password, expected) in [
            ("", "user", "password", "Choose a Rithmic system"),
            ("Rithmic 01", "", "password", "Enter the Rithmic user ID"),
            ("Rithmic 01", "user", "", "Enter the Rithmic password"),
            (
                "Rithmic 01",
                "us\ner",
                "password",
                "The Rithmic user ID is invalid",
            ),
        ] {
            assert_eq!(
                save_signed_in_login(&vault, login(system, user, password), |_| {
                    panic!("invalid fields never reach Rithmic")
                })
                .map_err(String::from),
                Err(expected.to_string())
            );
        }
        assert_eq!(load_summary(&vault), Ok(None));
    }

    #[test]
    fn a_login_rithmic_refuses_is_never_saved_and_keeps_the_earlier_one() {
        let vault = MemoryVault::default();
        save_signed_in_login(&vault, login("Rithmic 01", "kept", "kept"), |_| Ok(()))
            .expect("earlier login saves");
        let earlier = vault
            .load(RITHMIC_LOGIN_VAULT_KEY)
            .expect("load test fixture");
        for (refusal, expected) in [
            (
                RithmicSessionError::LoginRejected,
                "Rithmic refused this login for Rithmic Paper Trading. Check the user ID, \
                 password and system. If they are right, the account needs a paid market-data \
                 subscription and Aeris enabled by its broker or prop firm.",
            ),
            (
                RithmicSessionError::SystemUnavailable,
                "The Chicago (core) server does not offer Rithmic Paper Trading. Choose another \
                 system.",
            ),
            (
                RithmicSessionError::Connect,
                "Could not connect to the Rithmic server rprotocol.rithmic.com. Check the \
                 internet connection and firewall.",
            ),
            (
                RithmicSessionError::Deadline,
                "The Chicago (core) server stopped answering during sign-in. Try again.",
            ),
        ] {
            assert_eq!(
                save_signed_in_login(
                    &vault,
                    login("Rithmic Paper Trading", "fixture-user", "fixture-password"),
                    |_| Err(refusal),
                )
                .map_err(String::from),
                Err(expected.to_string())
            );
            assert_eq!(
                vault
                    .load(RITHMIC_LOGIN_VAULT_KEY)
                    .expect("load test fixture"),
                earlier
            );
        }
    }

    #[test]
    fn sign_in_failures_never_echo_credentials() {
        let credentials = login("Rithmic 01", "fixture-user", "fixture-password");
        for error in [
            RithmicSessionError::LoginRejected,
            RithmicSessionError::Resolve,
            RithmicSessionError::Protocol,
        ] {
            let message = sign_in_error(error, credentials);
            assert!(!message.contains("fixture-user"), "{message}");
            assert!(!message.contains("fixture-password"), "{message}");
        }
    }

    #[test]
    fn unreadable_saved_login_asks_to_save_again() {
        let vault = MemoryVault::default();
        vault
            .store(RITHMIC_LOGIN_VAULT_KEY, &[1, 0, 1, 0, 1, b'u', b'p'])
            .expect("store");
        assert_eq!(
            load_summary(&vault).map_err(String::from),
            Err("Saved Rithmic login is unreadable; save it again".to_string())
        );
    }

    #[test]
    fn discovered_systems_are_bounded_unique_and_selectable() {
        let mut names = vec![
            "Rithmic Paper Trading".to_string(),
            String::new(),
            "Rithmic Paper Trading".to_string(),
            "bad\u{7}name".to_string(),
            "x".repeat(MAXIMUM_RITHMIC_SYSTEM_NAME_BYTES + 1),
            "Rithmic 01".to_string(),
        ];
        names.extend((0..100).map(|index| format!("System {index}")));
        let systems = selectable_systems(names);
        assert_eq!(systems.len(), MAXIMUM_DISCOVERED_SYSTEMS);
        assert_eq!(systems[..2], ["Rithmic Paper Trading", "Rithmic 01"]);
    }

    #[test]
    fn every_server_is_listed_once_with_a_label() {
        let servers = RithmicServer::all().collect::<Vec<_>>();
        assert_eq!(servers.first(), Some(&chicago()));
        assert_eq!(RithmicServer::CORE, chicago());
        for server in &servers {
            let named_alike = servers
                .iter()
                .filter(|other| other.label() == server.label())
                .count();
            assert_eq!(named_alike, 1, "{server:?} needs its own label");
        }
    }
}
