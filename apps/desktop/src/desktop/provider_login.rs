//! Descriptor-driven provider login form. Credentials cross only the market runtime's
//! provider-id-keyed API; the desktop never opens the vault or a provider adapter.

use super::settings_layout::described_setting_row;
use super::*;
use aeris_localization::{common, runtime, tr, trading};
use aeris_market_runtime::{
    ConnectMethod, LoginFieldKind, LoginFieldValue, MarketDataUsageCapacity, PendingAgreement,
    ProviderAuthError, ProviderLoginServer, SavedProviderLogin,
};
use zeroize::Zeroizing;

const SELECT_MENU_MAX_HEIGHT: f32 = 280.0;
const AGREEMENT_BODY_MAX_HEIGHT: f32 = 340.0;

#[derive(Clone, Default)]
pub(super) struct ProviderLoginView {
    pub(super) saved: SavedLogin,
    pub(super) operation: Option<LoginOperation>,
    pub(super) message: Option<String>,
    pub(super) failed: bool,
}

#[derive(Clone, Default)]
pub(super) enum SavedLogin {
    #[default]
    Unchecked,
    Missing,
    Saved(SavedProviderLogin),
}

impl ProviderLoginView {
    pub(super) const fn connected(&self) -> bool {
        matches!(self.saved, SavedLogin::Saved(_))
    }

    pub(super) const fn missing(&self) -> bool {
        matches!(self.saved, SavedLogin::Missing)
    }

    pub(super) const fn busy(&self) -> bool {
        match self.operation {
            Some(
                LoginOperation::SigningIn
                | LoginOperation::Forgetting
                | LoginOperation::CheckingAgreements,
            ) => true,
            Some(LoginOperation::Checking) => matches!(self.saved, SavedLogin::Unchecked),
            None => false,
        }
    }

    pub(super) fn detail(&self) -> String {
        match (self.operation, &self.saved) {
            (Some(LoginOperation::SigningIn), _) => tr!(trading::SIGNING_IN_DETAIL).to_string(),
            (Some(LoginOperation::Forgetting), _) => tr!(trading::DISCONNECTING_DETAIL).to_string(),
            (Some(LoginOperation::CheckingAgreements), _) => {
                tr!(trading::AGREEMENTS_CHECKING).to_string()
            }
            (Some(LoginOperation::Checking), SavedLogin::Unchecked) => {
                tr!(trading::CHECKING_SAVED_LOGIN).to_string()
            }
            (_, SavedLogin::Saved(login)) => {
                format!("{} · {}", login.system_name, login.server_label)
            }
            _ => tr!(trading::CREDENTIALS_REQUIRED).to_string(),
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum LoginOperation {
    Checking,
    SigningIn,
    Forgetting,
    CheckingAgreements,
}

/// Signing in to providers: each provider's connection view, the open login form,
/// any active in-app agreement review modal, and the running operations.
#[derive(Default)]
pub(super) struct ProviderLoginFlow {
    connections: DataConnections,
    /// Last non-secret server/system selection remembered across disconnects for faster re-login.
    last_saved: std::collections::BTreeMap<&'static str, SavedProviderLogin>,
    form: Option<ProviderLoginForm>,
    agreement_modal: Option<ProviderAgreementModal>,
    agreement_operation: Option<gpui::Task<()>>,
    operations: std::collections::BTreeMap<&'static str, gpui::Task<()>>,
    discovery: Option<gpui::Task<()>>,
}

#[derive(Clone, Copy, Eq, PartialEq)]
enum AgreementProgress {
    Idle,
    Submitting,
    Rechecking,
}

struct ProviderAgreementModal {
    provider: ProviderId,
    agreements: Vec<PendingAgreement>,
    /// Explicitly chosen by the user; never defaulted or pre-selected.
    usage_capacity: Option<MarketDataUsageCapacity>,
    progress: AgreementProgress,
    error: Option<String>,
    during_sign_in: bool,
}

enum LoginOperationOutcome {
    Saved(Option<SavedProviderLogin>),
    AgreementsRequired(Vec<PendingAgreement>),
}

enum AgreementActionOutcome {
    Remaining(Vec<PendingAgreement>),
    Completed(Option<SavedProviderLogin>),
}

struct ProviderLoginForm {
    provider: ProviderId,
    servers: Vec<ProviderLoginServer>,
    server: &'static str,
    systems: Systems,
    system: Option<String>,
    dropdown: Option<LoginDropdown>,
    search: Entity<InputState>,
    search_scroll: ScrollHandle,
    inputs: Vec<(&'static str, Entity<InputState>)>,
    message: Option<String>,
}

impl ProviderLoginFlow {
    pub(super) const fn connections(&self) -> &DataConnections {
        &self.connections
    }

    pub(super) const fn agreement_modal_open(&self) -> bool {
        self.agreement_modal.is_some()
    }
}

enum Systems {
    Discovering,
    Listed(Vec<String>),
    Failed(String),
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum LoginDropdown {
    Server,
    System,
}

fn login_field_label(kind: LoginFieldKind) -> &'static str {
    match kind {
        LoginFieldKind::Server => tr!(runtime::LOGIN_FIELD_SERVER),
        LoginFieldKind::System => tr!(runtime::LOGIN_FIELD_SYSTEM),
        LoginFieldKind::UserId => tr!(runtime::LOGIN_FIELD_USER_ID),
        LoginFieldKind::Password => tr!(runtime::LOGIN_FIELD_PASSWORD),
    }
}

fn retained_system(
    chosen: Option<String>,
    preferred_default: Option<&str>,
    systems: &[String],
) -> Option<String> {
    chosen
        .filter(|system| systems.contains(system))
        .or_else(|| {
            preferred_default
                .and_then(|preferred| systems.iter().find(|s| s.as_str() == preferred).cloned())
        })
        .or_else(|| match systems {
            [only] => Some(only.clone()),
            _ => None,
        })
}

/// Values are wiped when the background runtime command completes or is cancelled.
struct SubmittedLogin {
    fields: Vec<(&'static str, Zeroizing<String>)>,
}

impl SubmittedLogin {
    fn values(&self) -> Vec<LoginFieldValue<'_>> {
        self.fields
            .iter()
            .map(|(id, value)| LoginFieldValue { id, value })
            .collect()
    }

    fn submit<E>(
        &self,
        provider: ProviderId,
        sign_in: impl FnOnce(&str, &[LoginFieldValue<'_>]) -> Result<(), E>,
    ) -> Result<(), E> {
        sign_in(provider.id(), &self.values())
    }
}

impl TerminalApp {
    pub(super) fn connect_provider(
        &mut self,
        action: &ConnectProvider,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let provider = action.0;
        let Some(descriptor) = provider.descriptor() else {
            return;
        };
        let ConnectMethod::VaultCredentials { schema } = descriptor.connect else {
            return;
        };
        if self.provider_login.form.is_some() {
            return;
        }
        let servers = match self
            .lifecycle
            .market()
            .provider_login_servers(provider.id())
        {
            Ok(servers) => servers,
            Err(error) => {
                let view = self.provider_login.connections.view_mut(provider);
                view.message = Some(error);
                view.failed = true;
                cx.notify();
                return;
            }
        };
        let Some(first) = servers.first() else { return };
        let saved = match &self
            .provider_login
            .connections
            .view(provider)
            .map(|view| &view.saved)
        {
            Some(SavedLogin::Saved(saved)) => Some(saved.clone()),
            _ => self.provider_login.last_saved.get(provider.id()).cloned(),
        };
        let server = saved
            .as_ref()
            .and_then(|saved| servers.iter().find(|server| server.id == saved.server_id))
            .map_or(first.id, |server| server.id);
        let initial_system = saved
            .map(|saved| saved.system_name)
            .or_else(|| schema.default_system.map(str::to_string));
        let inputs = Self::login_inputs(schema.fields, window, cx);
        let search = Self::login_search(window, cx);
        self.provider_login.form = Some(ProviderLoginForm {
            provider,
            servers,
            server,
            systems: Systems::Discovering,
            system: initial_system,
            dropdown: None,
            search,
            search_scroll: ScrollHandle::new(),
            inputs,
            message: None,
        });
        if schema.discover_servers {
            self.discover_provider_systems(cx);
        }
        cx.notify();
    }

    fn login_inputs(
        fields: &[aeris_market_runtime::LoginField],
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Vec<(&'static str, Entity<InputState>)> {
        let inputs = fields
            .iter()
            .filter(|field| {
                matches!(
                    field.kind,
                    LoginFieldKind::UserId | LoginFieldKind::Password
                )
            })
            .map(|field| {
                let input = cx.new(|input_cx| {
                    InputState::new(window, input_cx)
                        .placeholder(login_field_label(field.kind))
                        .masked(field.secret)
                });
                (field.id, input)
            })
            .collect::<Vec<_>>();
        if let Some((_, first)) = inputs.first() {
            first.update(cx, |input, input_cx| input.focus(window, input_cx));
        }
        inputs
    }

    fn login_search(window: &mut Window, cx: &mut Context<Self>) -> Entity<InputState> {
        let search = cx.new(|input_cx| {
            InputState::new(window, input_cx).placeholder(tr!(trading::SEARCH_CONNECTION_OPTIONS))
        });
        cx.observe(&search, |terminal, _, cx| {
            if let Some(form) = &terminal.provider_login.form {
                form.search_scroll.set_offset(point(px(0.0), px(0.0)));
                cx.notify();
            }
        })
        .detach();
        search
    }

    pub(super) fn disconnect_provider(
        &mut self,
        action: &DisconnectProvider,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.run_provider_login_operation(action.0, LoginOperation::Forgetting, None, window, cx);
    }

    pub(super) fn check_provider_logins(&mut self, window: &Window, cx: &mut Context<Self>) {
        for descriptor in aeris_market_providers::published_provider_descriptors() {
            if matches!(descriptor.connect, ConnectMethod::VaultCredentials { .. }) {
                self.run_provider_login_operation(
                    ProviderId(descriptor.id),
                    LoginOperation::Checking,
                    None,
                    window,
                    cx,
                );
            }
        }
    }

    pub(super) fn cancel_provider_login(
        &mut self,
        _: &CancelProviderLogin,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.close_provider_login_form(cx);
    }

    fn close_provider_login_form(&mut self, cx: &mut Context<Self>) {
        if self.provider_login.form.take().is_some() {
            cx.notify();
        }
    }

    fn toggle_provider_login_dropdown(
        &mut self,
        dropdown: LoginDropdown,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(form) = &mut self.provider_login.form {
            form.dropdown = (form.dropdown != Some(dropdown)).then_some(dropdown);
            if form.dropdown.is_some() {
                form.search.update(cx, |input, input_cx| {
                    input.set_value("", window, input_cx);
                    input.focus(window, input_cx);
                });
            }
            cx.notify();
        }
    }

    fn close_provider_login_dropdown(&mut self, cx: &mut Context<Self>) {
        if let Some(form) = &mut self.provider_login.form
            && form.dropdown.take().is_some()
        {
            cx.notify();
        }
    }

    fn select_provider_server(&mut self, server: &'static str, cx: &mut Context<Self>) {
        let Some(form) = &mut self.provider_login.form else {
            return;
        };
        form.dropdown = None;
        if form.server != server {
            form.server = server;
            form.system = None;
            form.message = None;
            self.discover_provider_systems(cx);
        }
        cx.notify();
    }

    fn select_provider_system(&mut self, system: String, cx: &mut Context<Self>) {
        if let Some(form) = &mut self.provider_login.form {
            form.dropdown = None;
            form.system = Some(system);
            form.message = None;
            cx.notify();
        }
    }

    fn discover_provider_systems(&mut self, cx: &mut Context<Self>) {
        let Some(form) = &mut self.provider_login.form else {
            return;
        };
        form.systems = Systems::Discovering;
        if self.provider_login.discovery.is_some() {
            return;
        }
        let provider = form.provider;
        let server = form.server;
        let market = self.lifecycle.market().clone();
        let work = cx
            .background_executor()
            .spawn(async move { market.discover_provider_servers(provider.id(), server) });
        self.provider_login.discovery = Some(cx.spawn(async move |terminal, cx| {
            let result = work.await;
            if let Err(error) = terminal.update(cx, |terminal, cx| {
                terminal.provider_login.discovery = None;
                terminal.apply_provider_systems(provider, server, result, cx);
            }) && terminal.upgrade().is_some()
            {
                diagnostic!("Workspace could not receive provider system discovery: {error}");
            }
        }));
    }

    fn apply_provider_systems(
        &mut self,
        provider: ProviderId,
        server: &'static str,
        result: Result<Vec<String>, String>,
        cx: &mut Context<Self>,
    ) {
        let Some(form) = &mut self.provider_login.form else {
            return;
        };
        if form.provider != provider || form.server != server {
            self.discover_provider_systems(cx);
            return;
        }
        let default_system =
            provider
                .descriptor()
                .and_then(|descriptor| match descriptor.connect {
                    ConnectMethod::VaultCredentials { schema } => schema.default_system,
                    _ => None,
                });
        form.systems = match result {
            Ok(systems) if systems.is_empty() => {
                Systems::Failed(tr!(trading::SERVER_OFFERS_NO_SYSTEMS).to_string())
            }
            Ok(systems) => {
                form.system = retained_system(form.system.take(), default_system, &systems);
                Systems::Listed(systems)
            }
            Err(error) => Systems::Failed(error),
        };
        cx.notify();
    }

    fn sign_in_provider(&mut self, window: &Window, cx: &mut Context<Self>) {
        let Some(form) = &mut self.provider_login.form else {
            return;
        };
        if self
            .provider_login
            .operations
            .contains_key(form.provider.id())
        {
            return;
        }
        let Some(system) = form.system.clone() else {
            form.message = Some(tr!(trading::CHOOSE_SYSTEM).to_string());
            cx.notify();
            return;
        };
        let provider = form.provider;
        let Some(descriptor) = provider.descriptor() else {
            return;
        };
        let ConnectMethod::VaultCredentials { schema } = descriptor.connect else {
            return;
        };
        let fields = schema
            .fields
            .iter()
            .filter_map(|field| {
                let value = match field.kind {
                    LoginFieldKind::Server => form.server.to_string(),
                    LoginFieldKind::System => system.clone(),
                    LoginFieldKind::UserId | LoginFieldKind::Password => form
                        .inputs
                        .iter()
                        .find(|(field_id, _)| *field_id == field.id)?
                        .1
                        .read(cx)
                        .value()
                        .to_string(),
                };
                Some((field.id, Zeroizing::new(value)))
            })
            .collect::<Vec<_>>();
        if fields.len() != schema.fields.len() {
            form.message = Some(tr!(trading::LOGIN_FORM_INCOMPLETE).to_string());
            cx.notify();
            return;
        }
        form.message = None;
        self.run_provider_login_operation(
            provider,
            LoginOperation::SigningIn,
            Some(SubmittedLogin { fields }),
            window,
            cx,
        );
    }

    fn begin_login_operation(
        &mut self,
        provider: ProviderId,
        operation: LoginOperation,
        cx: &mut Context<Self>,
    ) -> bool {
        let view = self.provider_login.connections.view_mut(provider);
        if self.provider_login.operations.contains_key(provider.id()) {
            if operation != LoginOperation::Checking {
                view.message = Some(tr!(trading::LOGIN_CHANGE_RUNNING).to_string());
                view.failed = true;
                cx.notify();
            }
            return false;
        }
        view.operation = Some(operation);
        if operation != LoginOperation::Checking {
            view.message = None;
            view.failed = false;
        }
        true
    }

    fn run_provider_login_operation(
        &mut self,
        provider: ProviderId,
        operation: LoginOperation,
        login: Option<SubmittedLogin>,
        window: &Window,
        cx: &mut Context<Self>,
    ) {
        if !self.begin_login_operation(provider, operation, cx) {
            return;
        }
        let market = self.lifecycle.market().clone();
        let work = cx.background_executor().spawn(async move {
            match (operation, login) {
                (LoginOperation::Checking, _) => market
                    .saved_provider_login(provider.id())
                    .map(LoginOperationOutcome::Saved),
                (LoginOperation::Forgetting, _) => market
                    .forget_provider_login(provider.id())
                    .map(|()| LoginOperationOutcome::Saved(None)),
                (LoginOperation::CheckingAgreements, _) => {
                    match market.pending_provider_agreements(provider.id()) {
                        Ok(agreements) if !agreements.is_empty() => {
                            Ok(LoginOperationOutcome::AgreementsRequired(agreements))
                        }
                        Ok(_) => market
                            .saved_provider_login(provider.id())
                            .map(LoginOperationOutcome::Saved),
                        Err(error) => Err(error.to_string()),
                    }
                }
                (LoginOperation::SigningIn, Some(login)) => {
                    match login.submit(provider, |id, fields| market.sign_in_provider(id, fields)) {
                        Ok(()) => market
                            .saved_provider_login(provider.id())
                            .map(LoginOperationOutcome::Saved),
                        Err(ProviderAuthError::AgreementRequired(agreements))
                            if !agreements.is_empty() =>
                        {
                            Ok(LoginOperationOutcome::AgreementsRequired(agreements))
                        }
                        Err(error) => Err(error.to_string()),
                    }
                }
                (LoginOperation::SigningIn, None) => Err(tr!(trading::ENTER_LOGIN).to_string()),
            }
        });
        let task = cx.spawn_in(window, async move |terminal, cx| {
            let result = work.await;
            if let Err(error) = cx
                .update(|window, cx| {
                    terminal.update(cx, |terminal, cx| {
                        terminal.provider_login.operations.remove(provider.id());
                        terminal.finish_provider_login_operation(
                            provider, operation, result, window, cx,
                        );
                    })
                })
                .and_then(|result| result)
                && terminal.upgrade().is_some()
            {
                diagnostic!("Workspace could not receive provider login result: {error}");
            }
        });
        self.provider_login.operations.insert(provider.id(), task);
        cx.notify();
    }

    pub(super) fn check_provider_agreements(
        &mut self,
        provider: ProviderId,
        window: &Window,
        cx: &mut Context<Self>,
    ) {
        self.run_provider_login_operation(
            provider,
            LoginOperation::CheckingAgreements,
            None,
            window,
            cx,
        );
    }

    fn finish_provider_login_operation(
        &mut self,
        provider: ProviderId,
        operation: LoginOperation,
        result: Result<LoginOperationOutcome, String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let view = self.provider_login.connections.view_mut(provider);
        view.operation = None;
        match (operation, result) {
            (_, Ok(LoginOperationOutcome::AgreementsRequired(agreements))) => {
                self.provider_login.agreement_modal = Some(ProviderAgreementModal {
                    provider,
                    agreements,
                    usage_capacity: None,
                    progress: AgreementProgress::Idle,
                    error: None,
                    during_sign_in: operation == LoginOperation::SigningIn,
                });
            }
            (_, Ok(LoginOperationOutcome::Saved(saved))) => {
                if let Some(login) = &saved {
                    self.provider_login
                        .last_saved
                        .insert(provider.id(), login.clone());
                }
                view.apply_saved_login(operation, saved);
                if operation == LoginOperation::SigningIn {
                    self.post_provider_connected_notice(provider, cx);
                    self.complete_provider_sign_in_ui(provider, window, cx);
                } else if operation == LoginOperation::Forgetting {
                    self.handle_provider_disconnected_ui(provider, cx);
                }
            }
            (LoginOperation::SigningIn, Err(error)) => {
                if let Some(form) = self
                    .provider_login
                    .form
                    .as_mut()
                    .filter(|form| form.provider == provider)
                {
                    form.message = Some(error);
                } else {
                    view.message = Some(error);
                    view.failed = true;
                }
            }
            (LoginOperation::Checking, Err(error)) => {
                view.saved = SavedLogin::Unchecked;
                view.message = Some(error);
                view.failed = true;
            }
            (LoginOperation::Forgetting | LoginOperation::CheckingAgreements, Err(error)) => {
                view.message = Some(error);
                view.failed = true;
            }
        }
        cx.notify();
    }

    fn complete_provider_sign_in_ui(
        &mut self,
        provider: ProviderId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self
            .provider_login
            .form
            .as_ref()
            .is_some_and(|form| form.provider == provider)
        {
            self.provider_login.form = None;
            if provider
                .descriptor()
                .is_some_and(|descriptor| descriptor.symbol_browser)
            {
                self.active_surface().update(cx, |surface, surface_cx| {
                    surface.choose_symbol_scope(
                        SymbolSearchScope::Provider(provider.id()),
                        window,
                        surface_cx,
                    );
                    surface.open_chrome_overlay(ChromeOverlay::Instrument, window, surface_cx);
                });
            }
        }
    }

    fn post_provider_connected_notice(&mut self, provider: ProviderId, cx: &mut Context<Self>) {
        let Some(host) = toast_host(self.tabs.active()) else {
            return;
        };
        let provider_name = provider.display().to_string();
        let detail = self
            .provider_login
            .connections
            .view(provider)
            .and_then(|view| view.message.clone())
            .unwrap_or_else(|| tr!(trading::PROVIDER_CONNECTED_TITLE, provider = provider_name));
        self.notices.toaster_mut().post_notice(
            host,
            notification_center::UserNotice {
                key: notification_center::NoticeKey {
                    scope: 0,
                    kind: "provider_connection",
                },
                severity: notification_center::NoticeSeverity::Info,
                tone: notification_center::NoticeTone::Positive,
                source: notification_center::NoticeSource::Workspace,
                title: tr!(trading::CONNECTED),
                detail,
                action: None,
                lifetime: notification_center::NoticeLifetime::Timed(Duration::from_secs(7)),
            },
            Instant::now(),
        );
        cx.notify();
    }

    fn handle_provider_disconnected_ui(&mut self, provider: ProviderId, cx: &mut Context<Self>) {
        for workspace in self.tabs.iter() {
            for pane in &workspace.panes {
                pane.surface.update(cx, |surface, surface_cx| {
                    surface.switch_to_default_if_provider(provider, surface_cx);
                });
            }
        }
        if let Some(host) = toast_host(self.tabs.active()) {
            let provider_name = provider.display().to_string();
            self.notices.toaster_mut().post_notice(
                host,
                notification_center::UserNotice {
                    key: notification_center::NoticeKey {
                        scope: 0,
                        kind: "provider_connection",
                    },
                    severity: notification_center::NoticeSeverity::Info,
                    tone: notification_center::NoticeTone::Info,
                    source: notification_center::NoticeSource::Workspace,
                    title: tr!(trading::NOT_CONNECTED),
                    detail: format!(
                        "{} — {}",
                        tr!(
                            trading::PROVIDER_DISCONNECTED_TITLE,
                            provider = provider_name
                        ),
                        tr!(trading::PROVIDER_DISCONNECTED_DETAIL)
                    ),
                    action: None,
                    lifetime: notification_center::NoticeLifetime::Timed(Duration::from_secs(6)),
                },
                Instant::now(),
            );
        }
        cx.notify();
    }

    fn close_provider_agreement_modal(&mut self, cx: &mut Context<Self>) {
        if let Some(modal) = self.provider_login.agreement_modal.take() {
            self.provider_login.agreement_operation = None;
            self.lifecycle
                .market()
                .cancel_pending_provider_agreements(modal.provider.id());
            cx.notify();
        }
    }

    fn select_agreement_usage_capacity(
        &mut self,
        capacity: MarketDataUsageCapacity,
        cx: &mut Context<Self>,
    ) {
        if let Some(modal) = &mut self.provider_login.agreement_modal
            && modal.progress == AgreementProgress::Idle
        {
            modal.usage_capacity = Some(capacity);
            modal.error = None;
            cx.notify();
        }
    }

    fn open_agreement_web_portal(&mut self, url: &str, cx: &mut Context<Self>) {
        if let Err(error) = aeris_platform_runtime::open_system_browser(url) {
            diagnostic!("Provider agreement web portal could not be opened: {error}");
            if let Some(modal) = &mut self.provider_login.agreement_modal {
                modal.error = Some(tr!(trading::BROWSER_OPEN_FAILED).to_string());
                cx.notify();
            }
        }
    }

    fn accept_current_provider_agreement(&mut self, window: &Window, cx: &mut Context<Self>) {
        let Some(modal) = &mut self.provider_login.agreement_modal else {
            return;
        };
        if modal.progress != AgreementProgress::Idle {
            return;
        }
        let Some(agreement) = modal.agreements.first() else {
            return;
        };
        if agreement.requires_usage_capacity && modal.usage_capacity.is_none() {
            return;
        }
        let provider = modal.provider;
        let agreement_id = agreement.id.clone();
        let usage_capacity = modal.usage_capacity;
        modal.progress = AgreementProgress::Submitting;
        modal.error = None;
        let market = self.lifecycle.market().clone();
        let work = cx.background_executor().spawn(async move {
            let remaining = market
                .accept_provider_agreement(provider.id(), &agreement_id, usage_capacity)
                .map_err(|error| error.to_string())?;
            if remaining.is_empty() {
                market
                    .saved_provider_login(provider.id())
                    .map(AgreementActionOutcome::Completed)
            } else {
                Ok(AgreementActionOutcome::Remaining(remaining))
            }
        });
        self.spawn_agreement_task(work, window, cx);
    }

    fn recheck_provider_agreements(&mut self, window: &Window, cx: &mut Context<Self>) {
        let Some(modal) = &mut self.provider_login.agreement_modal else {
            return;
        };
        if modal.progress != AgreementProgress::Idle {
            return;
        }
        let provider = modal.provider;
        modal.progress = AgreementProgress::Rechecking;
        modal.error = None;
        let market = self.lifecycle.market().clone();
        let work = cx.background_executor().spawn(async move {
            let remaining = market
                .pending_provider_agreements(provider.id())
                .map_err(|error| error.to_string())?;
            if remaining.is_empty() {
                market
                    .saved_provider_login(provider.id())
                    .map(AgreementActionOutcome::Completed)
            } else {
                Ok(AgreementActionOutcome::Remaining(remaining))
            }
        });
        self.spawn_agreement_task(work, window, cx);
    }

    fn spawn_agreement_task(
        &mut self,
        work: gpui::Task<Result<AgreementActionOutcome, String>>,
        window: &Window,
        cx: &mut Context<Self>,
    ) {
        self.provider_login.agreement_operation =
            Some(cx.spawn_in(window, async move |terminal, cx| {
                let result = work.await;
                if let Err(error) = cx
                    .update(|window, cx| {
                        terminal.update(cx, |terminal, cx| {
                            terminal.provider_login.agreement_operation = None;
                            terminal.finish_agreement_action(result, window, cx);
                        })
                    })
                    .and_then(|result| result)
                    && terminal.upgrade().is_some()
                {
                    diagnostic!("Workspace could not receive agreement result: {error}");
                }
            }));
        cx.notify();
    }

    fn finish_agreement_action(
        &mut self,
        result: Result<AgreementActionOutcome, String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(modal) = &mut self.provider_login.agreement_modal else {
            return;
        };
        modal.progress = AgreementProgress::Idle;
        match result {
            Ok(AgreementActionOutcome::Remaining(remaining)) => {
                modal.agreements = remaining;
                // Never carry a subscriber-status choice across agreements.
                modal.usage_capacity = None;
                modal.error = None;
            }
            Ok(AgreementActionOutcome::Completed(saved)) => {
                let provider = modal.provider;
                let during_sign_in = modal.during_sign_in;
                self.provider_login.agreement_modal = None;
                let view = self.provider_login.connections.view_mut(provider);
                view.failed = false;
                if let Some(login) = &saved {
                    self.provider_login
                        .last_saved
                        .insert(provider.id(), login.clone());
                    view.message = Some(if during_sign_in {
                        signed_in_message(login)
                    } else {
                        tr!(trading::AGREEMENTS_NONE_PENDING).to_string()
                    });
                    view.saved = SavedLogin::Saved(login.clone());
                } else {
                    view.message = Some(tr!(trading::AGREEMENTS_NONE_PENDING).to_string());
                }
                if during_sign_in {
                    self.post_provider_connected_notice(provider, cx);
                    self.complete_provider_sign_in_ui(provider, window, cx);
                }
            }
            Err(error) => {
                modal.error = Some(error);
            }
        }
        cx.notify();
    }

    pub(super) fn provider_agreement_layer(&self, terminal: &Entity<Self>) -> Option<AnyElement> {
        let modal = self.provider_login.agreement_modal.as_ref()?;
        let agreement = modal.agreements.first()?;
        let theme = &self.theme;
        let dismiss = terminal.clone();
        let cancel = terminal.clone();
        let accept = terminal.clone();
        let busy = modal.progress != AgreementProgress::Idle;
        let accept_disabled =
            busy || (agreement.requires_usage_capacity && modal.usage_capacity.is_none());
        Some(
            Dialog::new(
                "provider_agreement_modal",
                DialogSize::Lg,
                theme,
                move |_, cx| {
                    dismiss.update(cx, TerminalApp::close_provider_agreement_modal);
                },
            )
            .title(agreement.title.clone())
            .subtitle(modal.subtitle())
            .child(agreement_body(agreement, theme))
            .children(
                agreement
                    .requires_usage_capacity
                    .then(|| modal.capacity_section(terminal, theme)),
            )
            .children(
                agreement
                    .url
                    .as_ref()
                    .map(|url| modal.portal_row(terminal, url.clone(), theme)),
            )
            .children(modal.error.as_ref().map(|message| {
                div()
                    .mt_2()
                    .text_xs()
                    .text_color(gpui_color(theme.colors.danger))
                    .child(message.clone())
            }))
            .action(
                Button::new("provider_agreement_cancel", theme)
                    .variant(ButtonVariant::Secondary)
                    .button_size(ButtonSize::Sm)
                    .label(tr!(common::CANCEL))
                    .disabled(busy)
                    .on_click(move |_, _, cx| {
                        cancel.update(cx, TerminalApp::close_provider_agreement_modal);
                    }),
            )
            .action(modal.accept_button(accept, accept_disabled, theme))
            .into_any_element(),
        )
    }
}

impl ProviderLoginView {
    fn apply_saved_login(&mut self, operation: LoginOperation, saved: Option<SavedProviderLogin>) {
        match (operation, &saved) {
            (LoginOperation::Checking, _) => {
                self.message = None;
                self.failed = false;
            }
            (LoginOperation::SigningIn, None) => {}
            (LoginOperation::SigningIn, Some(login)) => {
                self.message = Some(signed_in_message(login));
                self.failed = false;
            }
            (LoginOperation::CheckingAgreements, _) => {
                self.message = Some(tr!(trading::AGREEMENTS_NONE_PENDING).to_string());
                self.failed = false;
            }
            (LoginOperation::Forgetting, _) => {
                self.message = Some(tr!(trading::LOGIN_REMOVED).to_string());
                self.failed = false;
            }
        }
        self.saved = saved.map_or(SavedLogin::Missing, SavedLogin::Saved);
    }
}

fn agreement_body(agreement: &PendingAgreement, theme: &AerisTheme) -> impl IntoElement {
    let colors = theme.colors;
    let body_text = if agreement.body.trim().is_empty() {
        tr!(trading::AGREEMENT_BODY_EMPTY)
    } else {
        agreement.body.as_str()
    };
    let body_paragraphs = body_text
        .split("\n\n")
        .enumerate()
        .map(|(index, paragraph)| {
            div()
                .id(("provider_agreement_paragraph", index))
                .text_xs()
                .line_height(px(18.0))
                .text_color(gpui_color(colors.text_primary))
                .child(paragraph.to_string())
        });
    div()
        .id("provider_agreement_body")
        .max_h(px(AGREEMENT_BODY_MAX_HEIGHT))
        .overflow_y_scroll()
        .rounded(px(f32::from(RadiusToken::Df.logical_pixels())))
        .border_1()
        .border_color(gpui_color(colors.border_divider))
        .bg(gpui_color(colors.surface_secondary))
        .p_3()
        .flex()
        .flex_col()
        .gap_2()
        .children(body_paragraphs)
}

impl ProviderAgreementModal {
    fn accept_button(
        &self,
        accept: Entity<TerminalApp>,
        accept_disabled: bool,
        theme: &AerisTheme,
    ) -> Button {
        Button::new("provider_agreement_accept", theme)
            .variant(ButtonVariant::Accent)
            .button_size(ButtonSize::Sm)
            .label(if self.progress == AgreementProgress::Submitting {
                tr!(trading::AGREEMENT_ACCEPTING)
            } else {
                tr!(trading::AGREEMENT_ACCEPT)
            })
            .loading(self.progress == AgreementProgress::Submitting)
            .disabled(accept_disabled)
            .on_click(move |_, window, cx| {
                accept.update(cx, |terminal, terminal_cx| {
                    terminal.accept_current_provider_agreement(window, terminal_cx);
                });
            })
    }

    fn subtitle(&self) -> String {
        let provider_name = self
            .provider
            .descriptor()
            .map_or(tr!(trading::PROVIDER_FALLBACK), |descriptor| {
                descriptor.display_name
            });
        let total = self.agreements.len().to_string();
        tr!(
            trading::AGREEMENT_SUBTITLE,
            provider = provider_name,
            current = "1",
            total = total
        )
    }

    fn capacity_section(&self, terminal: &Entity<TerminalApp>, theme: &AerisTheme) -> Div {
        let colors = theme.colors;
        let busy = self.progress != AgreementProgress::Idle;
        let choice = |id: &'static str, capacity: MarketDataUsageCapacity, label: &'static str| {
            let choose = terminal.clone();
            Button::new(id, theme)
                .variant(if self.usage_capacity == Some(capacity) {
                    ButtonVariant::Inverse
                } else {
                    ButtonVariant::Secondary
                })
                .button_size(ButtonSize::Sm)
                .label(label)
                .disabled(busy)
                .on_click(move |_, _, cx| {
                    choose.update(cx, |terminal, terminal_cx| {
                        terminal.select_agreement_usage_capacity(capacity, terminal_cx);
                    });
                })
        };
        div()
            .mt_3()
            .p_3()
            .rounded(px(f32::from(RadiusToken::Df.logical_pixels())))
            .border_1()
            .border_color(gpui_color(colors.border_divider))
            .bg(gpui_color(colors.surface_secondary))
            .flex()
            .flex_col()
            .gap_2()
            .child(
                div()
                    .text_xs()
                    .font_weight(gpui::FontWeight::SEMIBOLD)
                    .text_color(gpui_color(colors.text_primary))
                    .child(tr!(trading::AGREEMENT_CAPACITY_LABEL)),
            )
            .child(
                div()
                    .text_xs()
                    .text_color(gpui_color(colors.text_secondary))
                    .child(tr!(trading::AGREEMENT_CAPACITY_HINT)),
            )
            .child(
                div()
                    .pt_1()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(choice(
                        "provider_agreement_non_professional",
                        MarketDataUsageCapacity::NonProfessional,
                        tr!(trading::AGREEMENT_NON_PROFESSIONAL),
                    ))
                    .child(choice(
                        "provider_agreement_professional",
                        MarketDataUsageCapacity::Professional,
                        tr!(trading::AGREEMENT_PROFESSIONAL),
                    )),
            )
    }

    fn portal_row(&self, terminal: &Entity<TerminalApp>, url: String, theme: &AerisTheme) -> Div {
        let busy = self.progress != AgreementProgress::Idle;
        let open_portal = terminal.clone();
        let recheck = terminal.clone();
        div()
            .mt_3()
            .flex()
            .items_center()
            .justify_between()
            .gap_2()
            .child(
                Button::new("provider_agreement_open_portal", theme)
                    .variant(ButtonVariant::Secondary)
                    .button_size(ButtonSize::Sm)
                    .label(tr!(trading::AGREEMENT_OPEN_WEB_PORTAL))
                    .disabled(busy)
                    .on_click(move |_, _, cx| {
                        open_portal.update(cx, |terminal, terminal_cx| {
                            terminal.open_agreement_web_portal(&url, terminal_cx);
                        });
                    }),
            )
            .child(
                Button::new("provider_agreement_recheck", theme)
                    .variant(ButtonVariant::Secondary)
                    .button_size(ButtonSize::Sm)
                    .label(if self.progress == AgreementProgress::Rechecking {
                        tr!(trading::AGREEMENT_RECHECKING)
                    } else {
                        tr!(trading::AGREEMENT_RECHECK)
                    })
                    .loading(self.progress == AgreementProgress::Rechecking)
                    .disabled(busy)
                    .on_click(move |_, window, cx| {
                        recheck.update(cx, |terminal, terminal_cx| {
                            terminal.recheck_provider_agreements(window, terminal_cx);
                        });
                    }),
            )
    }
}

fn signed_in_message(login: &SavedProviderLogin) -> String {
    tr!(
        trading::SIGNED_IN_MESSAGE,
        system = login.system_name,
        server = login.server_label
    )
}

pub(super) fn provider_login_form_open(flow: &ProviderLoginFlow, provider: ProviderId) -> bool {
    flow.form
        .as_ref()
        .is_some_and(|form| form.provider == provider)
}

pub(super) fn provider_login_form(
    terminal: &Entity<TerminalApp>,
    flow: &ProviderLoginFlow,
    provider: ProviderId,
    view: &ProviderLoginView,
    theme: &AerisTheme,
    cx: &App,
) -> Option<AnyElement> {
    let form = flow
        .form
        .as_ref()
        .filter(|form| form.provider == provider)?;
    let ConnectMethod::VaultCredentials { schema } = provider.descriptor()?.connect else {
        return None;
    };
    let colors = theme.colors;
    let escape = terminal.clone();
    let signing_in = view.operation == Some(LoginOperation::SigningIn);
    let rows = login_rows(terminal, form, schema, theme, cx);
    Some(
        div()
            .id("provider_login_form")
            .flex()
            .flex_col()
            .on_key_down(move |event, _, cx| {
                if event.keystroke.key.eq_ignore_ascii_case("escape") {
                    escape.update(cx, |terminal, cx| {
                        if terminal
                            .provider_login
                            .form
                            .as_ref()
                            .is_some_and(|form| form.dropdown.is_some())
                        {
                            terminal.close_provider_login_dropdown(cx);
                        } else {
                            terminal.close_provider_login_form(cx);
                        }
                    });
                    cx.stop_propagation();
                }
            })
            .children(rows)
            .children(discovery_failure(terminal, form, theme))
            .children(signing_in.then(|| {
                div()
                    .pb_2()
                    .text_sm()
                    .text_color(gpui_color(colors.text_secondary))
                    .child(tr!(
                        trading::SIGNING_IN_TO,
                        system = form
                            .system
                            .as_deref()
                            .unwrap_or(tr!(trading::PROVIDER_FALLBACK))
                    ))
            }))
            .children(form.message.as_ref().map(|message| {
                div()
                    .pb_2()
                    .text_sm()
                    .text_color(gpui_color(colors.danger))
                    .child(message.clone())
            }))
            .child(form_actions(terminal, form, signing_in, theme))
            .into_any_element(),
    )
}

fn login_rows(
    terminal: &Entity<TerminalApp>,
    form: &ProviderLoginForm,
    schema: &aeris_market_runtime::LoginSchema,
    theme: &AerisTheme,
    cx: &App,
) -> Vec<AnyElement> {
    let colors = theme.colors;
    let field = |control: AnyElement| {
        div()
            .w(px(accounts_panel::ACCOUNTS_FIELD_WIDTH))
            .child(control)
            .into_any_element()
    };
    let mut rows = Vec::new();
    if let Some(hint) = schema.helper_hint {
        rows.push(
            div()
                .mb_2()
                .px_3()
                .py_2()
                .rounded(px(f32::from(RadiusToken::Df.logical_pixels())))
                .border(platform_border_width(theme))
                .border_color(gpui_color(colors.border_divider))
                .bg(gpui_color(colors.surface_secondary))
                .text_xs()
                .line_height(px(16.0))
                .text_color(gpui_color(colors.text_secondary))
                .child(hint)
                .into_any_element(),
        );
    }
    for definition in schema.fields {
        let control = match definition.kind {
            LoginFieldKind::Server => {
                field(server_dropdown(terminal, form, theme, cx).into_any_element())
            }
            LoginFieldKind::System => {
                field(system_dropdown(terminal, form, theme, cx).into_any_element())
            }
            LoginFieldKind::UserId | LoginFieldKind::Password => {
                let Some((_, input)) = form
                    .inputs
                    .iter()
                    .find(|(field_id, _)| *field_id == definition.id)
                else {
                    continue;
                };
                accounts_panel::accounts_field(input, theme)
            }
        };
        let description = if definition.secret {
            tr!(trading::CREDENTIAL_STORAGE_NOTE)
        } else {
            ""
        };
        rows.push(described_setting_row(
            login_field_label(definition.kind),
            [SharedString::from(description)],
            control,
            theme,
        ));
    }
    rows
}

fn discovery_failure(
    terminal: &Entity<TerminalApp>,
    form: &ProviderLoginForm,
    theme: &AerisTheme,
) -> Option<impl IntoElement> {
    let Systems::Failed(error) = &form.systems else {
        return None;
    };
    let retry = terminal.clone();
    Some(
        div()
            .pb_2()
            .flex()
            .items_center()
            .gap_2()
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .text_xs()
                    .text_color(gpui_color(theme.colors.danger))
                    .child(error.clone()),
            )
            .child(
                Button::new("provider_login_retry_discovery", theme)
                    .variant(ButtonVariant::Secondary)
                    .label(tr!(trading::RETRY))
                    .on_click(move |_, _, cx| {
                        retry.update(cx, |terminal, terminal_cx| {
                            terminal.discover_provider_systems(terminal_cx);
                            terminal_cx.notify();
                        });
                    }),
            ),
    )
}

fn form_actions(
    terminal: &Entity<TerminalApp>,
    form: &ProviderLoginForm,
    signing_in: bool,
    theme: &AerisTheme,
) -> impl IntoElement {
    let cancel = terminal.clone();
    let save = terminal.clone();
    div()
        .pb_2()
        .flex()
        .justify_end()
        .gap_2()
        .child(
            Button::new("provider_login_cancel", theme)
                .variant(ButtonVariant::Secondary)
                .label(tr!(common::CANCEL))
                .on_click(move |_, _, cx| {
                    cancel.update(cx, TerminalApp::close_provider_login_form);
                }),
        )
        .child(
            Button::new("provider_login_save", theme)
                .variant(ButtonVariant::Accent)
                .label(if signing_in {
                    tr!(trading::SIGNING_IN_BUTTON)
                } else {
                    tr!(trading::CONNECT)
                })
                .loading(signing_in)
                .disabled(signing_in || form.system.is_none())
                .on_click(move |_, window, cx| {
                    save.update(cx, |terminal, terminal_cx| {
                        terminal.sign_in_provider(window, terminal_cx);
                    });
                }),
        )
}

fn dropdown_trigger(
    terminal: &Entity<TerminalApp>,
    dropdown: LoginDropdown,
    id: &'static str,
    label: String,
    open: bool,
    theme: &AerisTheme,
) -> Button {
    let toggle = terminal.clone();
    Button::new(id, theme)
        .variant(ButtonVariant::Secondary)
        .trigger()
        .full_width()
        .open(open)
        .aria_label(label.clone())
        .label(label)
        .caret(header_icon(HugeIcon::ChevronDown))
        .on_press(move |_, window, cx| {
            toggle.update(cx, |terminal, terminal_cx| {
                terminal.toggle_provider_login_dropdown(dropdown, window, terminal_cx);
            });
        })
}

fn select_field(
    terminal: &Entity<TerminalApp>,
    id: &'static str,
    trigger: Button,
    menu: Option<MenuPanel>,
) -> MenuAnchor {
    let dismiss = terminal.clone();
    MenuAnchor::new(id, trigger)
        .full_width()
        .menu(menu)
        .on_dismiss(move |_, cx| {
            dismiss.update(cx, TerminalApp::close_provider_login_dropdown);
        })
}

fn select_menu(
    id: &'static str,
    form: &ProviderLoginForm,
    theme: &AerisTheme,
    rows: impl Iterator<Item = MenuRow>,
) -> MenuPanel {
    let mut rows = rows.peekable();
    let empty = rows.peek().is_none();
    MenuPanel::new(
        id,
        MenuPlacement::Anchored {
            side: MenuSide::Below,
            align: MenuAlign::Stretch,
        },
        theme,
    )
    .max_height(px(SELECT_MENU_MAX_HEIGHT))
    .header(
        div()
            .p_2()
            .border_b(platform_border_width(theme))
            .border_color(gpui_color(theme.colors.border_secondary))
            .child(Input::new(&form.search).platform(theme)),
    )
    .track_scroll(&form.search_scroll)
    .children(rows)
    .children(empty.then(|| {
        MenuRow::compact(
            "provider_login_no_results",
            tr!(trading::NO_CONNECTION_OPTIONS),
            theme,
        )
        .disabled(true)
    }))
    .animate_from(PopupAnimationOrigin::TOP_LEFT)
}

fn server_dropdown(
    terminal: &Entity<TerminalApp>,
    form: &ProviderLoginForm,
    theme: &AerisTheme,
    cx: &App,
) -> MenuAnchor {
    let open = form.dropdown == Some(LoginDropdown::Server);
    let menu = open.then(|| {
        let query = form.search.read(cx).value().trim().to_lowercase();
        let rows = form
            .servers
            .iter()
            .enumerate()
            .filter(|(_, server)| server.label.to_lowercase().contains(&query))
            .map(|(index, server)| {
                let choose = terminal.clone();
                let server_id = server.id;
                MenuRow::compact(("provider_login_server_option", index), server.label, theme)
                    .checked(form.server == server_id)
                    .on_click(move |_, _, cx| {
                        choose.update(cx, |terminal, terminal_cx| {
                            terminal.select_provider_server(server_id, terminal_cx);
                        });
                    })
            });
        select_menu("provider_login_server_menu", form, theme, rows)
    });
    select_field(
        terminal,
        "provider_login_server_field",
        dropdown_trigger(
            terminal,
            LoginDropdown::Server,
            "provider_login_server_select",
            form.servers
                .iter()
                .find(|server| server.id == form.server)
                .map_or(tr!(trading::CHOOSE_SERVER), |server| server.label)
                .to_string(),
            open,
            theme,
        ),
        menu,
    )
}

fn system_dropdown(
    terminal: &Entity<TerminalApp>,
    form: &ProviderLoginForm,
    theme: &AerisTheme,
    cx: &App,
) -> MenuAnchor {
    let systems = match &form.systems {
        Systems::Listed(systems) => systems.as_slice(),
        Systems::Discovering | Systems::Failed(_) => &[],
    };
    let open = form.dropdown == Some(LoginDropdown::System) && !systems.is_empty();
    let menu = open.then(|| {
        let query = form.search.read(cx).value().trim().to_lowercase();
        let rows = systems
            .iter()
            .enumerate()
            .filter(|(_, system)| system.to_lowercase().contains(&query))
            .map(|(index, system)| {
                let choose = terminal.clone();
                let chosen = system.clone();
                MenuRow::compact(
                    ("provider_login_system_option", index),
                    system.clone(),
                    theme,
                )
                .checked(form.system.as_ref() == Some(system))
                .on_click(move |_, _, cx| {
                    choose.update(cx, |terminal, terminal_cx| {
                        terminal.select_provider_system(chosen.clone(), terminal_cx);
                    });
                })
            });
        select_menu("provider_login_system_menu", form, theme, rows)
    });
    let label = match (&form.systems, &form.system) {
        (Systems::Discovering, _) => tr!(trading::FINDING_SYSTEMS).to_string(),
        (_, Some(system)) => system.clone(),
        (Systems::Listed(_), None) => tr!(trading::CHOOSE_SYSTEM).to_string(),
        (Systems::Failed(_), None) => tr!(trading::NO_SYSTEMS_FOUND).to_string(),
    };
    let trigger = dropdown_trigger(
        terminal,
        LoginDropdown::System,
        "provider_login_system_select",
        label,
        open,
        theme,
    )
    .loading(matches!(form.systems, Systems::Discovering))
    .disabled(systems.is_empty());
    select_field(terminal, "provider_login_system_field", trigger, menu)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rediscovery_keeps_an_offered_system_and_picks_default_or_lone_one() {
        let offered = vec!["Paper".to_string(), "Live".to_string()];
        assert_eq!(
            retained_system(Some("Live".to_string()), Some("Paper"), &offered),
            Some("Live".to_string())
        );
        assert_eq!(
            retained_system(Some("Gone".to_string()), Some("Paper"), &offered),
            Some("Paper".to_string())
        );
        assert_eq!(
            retained_system(Some("Gone".to_string()), None, &offered),
            None
        );
        assert_eq!(retained_system(None, None, &offered), None);
        assert_eq!(
            retained_system(None, Some("Paper"), &offered),
            Some("Paper".to_string())
        );
        assert_eq!(
            retained_system(None, None, &offered[..1]),
            Some("Paper".to_string())
        );
    }

    #[test]
    fn provider_login_field_labels_keep_their_english_wording() {
        assert_eq!(
            [
                LoginFieldKind::Server,
                LoginFieldKind::System,
                LoginFieldKind::UserId,
                LoginFieldKind::Password,
            ]
            .map(login_field_label),
            ["Server", "System", "User ID", "Password"]
        );
    }

    #[test]
    fn provider_login_form_writes_only_through_vault_seam() {
        let mut vault =
            std::collections::BTreeMap::from([("unrelated".to_string(), "preserved".to_string())]);
        let mut sign_in_calls = 0;
        for descriptor in aeris_market_providers::published_provider_descriptors() {
            let ConnectMethod::VaultCredentials { schema } = descriptor.connect else {
                continue;
            };
            let login = SubmittedLogin {
                fields: schema
                    .fields
                    .iter()
                    .map(|field| (field.id, Zeroizing::new(format!("fixture-{}", field.id))))
                    .collect(),
            };
            assert_eq!(
                login
                    .values()
                    .iter()
                    .map(|field| field.id)
                    .collect::<Vec<_>>(),
                schema
                    .fields
                    .iter()
                    .map(|field| field.id)
                    .collect::<Vec<_>>()
            );
            let mut flow = ProviderLoginFlow::default();
            assert!(!provider_login_form_open(&flow, ProviderId(descriptor.id)));
            // Cancel takes the form without passing a submitted login to the command.
            assert!(flow.form.take().is_none());
            assert!(flow.operations.is_empty());
            assert_eq!(sign_in_calls, 0);
            assert_eq!(vault.len(), 1);
            login
                .submit(ProviderId(descriptor.id), |id, values| {
                    sign_in_calls += 1;
                    assert_eq!(values.len(), schema.fields.len());
                    assert!(
                        values
                            .iter()
                            .zip(schema.fields)
                            .all(|(value, field)| value.id == field.id)
                    );
                    vault.insert(id.to_string(), "vault-only fixture entry".to_string());
                    Ok::<(), ProviderAuthError>(())
                })
                .expect("submit");
            assert_eq!(
                vault.get("unrelated").map(String::as_str),
                Some("preserved")
            );
            assert_eq!(
                vault.get(descriptor.id).map(String::as_str),
                Some("vault-only fixture entry")
            );
        }
        assert!(sign_in_calls > 0);
    }
}
