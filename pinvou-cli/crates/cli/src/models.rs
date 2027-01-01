//! `models` + `settings` families (GUI parity). The `settings` top-level token
//! is an alias routed here by the dispatcher (values[0] == "settings"); parse
//! enforces that the alias only accepts settings subcommands while the
//! `models` token only accepts models subcommands.
//!
//! Pure-storage operations (everything except the connection probes) call the
//! same feature-layer building blocks the GUI commands in
//! `pinvou3-app/src-tauri/src/app/commands/settings.rs` use:
//! `pinvou3_lib::platform::prefs::UserPrefs` load -> mutate -> save via
//! `update_transaction` (cross-process flock + in-process lock + atomic
//! write + migrations + memory-locale policy — round-40 review M7 gave the
//! transaction an OS-level lock because this family made the CLI the second
//! writer process of settings.json) and
//! `pinvou3_lib::platform::credential_store` for API keys. No Tauri host is
//! booted.
//!
//! Three of the four network paths mirror a real GUI counterpart, and the
//! fourth has none — the distinction matters because it decides what the
//! command is allowed to claim:
//!
//! - `models test` mirrors `probe_model_connection`
//!   (app/commands/settings.rs), a real `GET {base}/models`.
//! - `models probe-local` mirrors `probe_local_server_kind`
//!   (app/commands/settings.rs) over `core::model_endpoint`, a real set of
//!   signature probes.
//! - `models discover` mirrors the GUI's endpoint model discovery
//!   (`probe_endpoint_models`, the frozen ladder over
//!   `core::endpoint_discovery`): the same per-protocol probing, listing and
//!   error classification, reimplemented on the blocking client. The GUI also
//!   back-fills missing lengths from its model-length catalog; the CLI has
//!   no catalog access, so every fact source stays `endpoint`.
//! - `settings search test` has NO GUI counterpart: the desktop app ships no
//!   search-provider test at all. It is a CLI-only command, so its contract
//!   is anchored on two in-repo facts instead of on a mirrored function —
//!   the provider endpoints and auth schemes in
//!   `CodeWhale/crates/tui/src/tools/web_search.rs` (what a real search
//!   request actually sends), and the credential resolution order of
//!   `features/assistant/platform/bridge.rs::search_api_key` (what a real
//!   search request resolves its key from).
//!
//! Those app functions live in the app-private `app` / `core` modules and are
//! not exported through `pinvou3_lib`, so the exact semantics are
//! reimplemented here on a blocking reqwest client (no async runtime). Live
//! endpoints are exercised by exactly three `#[ignore]` opt-in tests
//! (tests/models_contract.rs), and none of them cover this module's two
//! mirrored network commands: the Bing probe and the live-key search probe
//! exercise `settings search test`, and the third runs `models probe-local`
//! against a local inference server. `models test` and `models discover`
//! have NO `#[ignore]` live test — their network behavior is covered only by
//! the loopback HTTP mocks of the default tests, alongside the offline
//! parsing, classification and formatting units.

use std::collections::BTreeMap;
use std::io::Read as _;
use std::time::Duration;

use pinvou3_lib::features::sessions::{
    LaneModeDefaultJournal, ModeLane, SerializableMode, apply_lane_mode_default,
};
use pinvou3_lib::platform::credential_store::{
    CredentialReference, CredentialState, CredentialStore, SystemCredentialStore, redact_secret,
};
use pinvou3_lib::platform::prefs::{
    ColorScheme, CredentialRestore, CredentialRestoreFailure, CredentialStateOps, Language,
    MODEL_API_KEY_ENV_OVERRIDE, MODEL_PROVIDER_KIND_CODING_PLAN, MODEL_PROVIDER_KIND_CUSTOM,
    MODEL_PROVIDER_KIND_OFFICIAL_API, ModelPreset, PREVIOUS_CREDENTIAL_UNVERIFIED_MESSAGE,
    PreviousCredential, SavedModel, SearchProvider, Theme, UserPrefs, capture_previous_credential,
    restore_credential_after_failed_commit,
};

use crate::support::{
    collapse_control_characters, ensure_env_var_name, render, require_yes, resolve_secret, success,
};
use crate::{CliError, CliOutcome, ExitCode, OutputMode};

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ModelsCommand {
    List,
    Add(AddModel),
    Edit(EditModel),
    Remove {
        id: String,
        yes: bool,
    },
    Use {
        id: String,
    },
    Show {
        id: String,
        reveal_key: bool,
    },
    Test {
        id: String,
    },
    ProbeLocal {
        url: Option<String>,
        api_key_env: Option<String>,
        model_id: Option<String>,
    },
    Discover {
        base_url: String,
        api_key_env: Option<String>,
        preset: Option<ModelPreset>,
        wire: Option<DiscoveryProtocol>,
        json: bool,
    },
    SettingsGet {
        key: Option<SettingsKey>,
    },
    SettingsSet {
        key: SettingsKey,
        value: SettingsValue,
    },
    SearchList,
    SearchSet {
        provider: SearchProvider,
        api_key_env: Option<String>,
        clear: bool,
        yes: bool,
    },
    SearchTest {
        provider: SearchProvider,
    },
}

/// The `models add` payload: every flag value named once here, so the
/// command variant, the execute arm and the `add` worker pass one struct
/// instead of re-listing eleven fields positionally.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AddModel {
    pub preset: ModelPreset,
    pub name: String,
    pub model: String,
    pub base_url: String,
    pub api_key_env: Option<String>,
    pub api_key_stdin: bool,
    pub context_window: Option<u32>,
    pub max_output: Option<u32>,
    pub reasoning_effort: Option<String>,
    pub metadata: ModelMetadata,
    pub set_active: bool,
}

/// The `models edit` payload: the target id, the parsed [`ModelEdit`] patch
/// and the credential / destructive-consent / activation flags, named once
/// instead of flowing through a nine-parameter worker signature.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EditModel {
    pub id: String,
    pub changes: Box<ModelEdit>,
    pub api_key_env: Option<String>,
    pub api_key_stdin: bool,
    pub clear_api_key: bool,
    pub yes: bool,
    pub set_active: bool,
}

/// The optional model metadata the GUI's model form sends on every save
/// (`pinvou3-app/src/features/settings/SettingsView.jsx` `onSave`: `alias`,
/// `provider_kind`, `vendor`, `endpoint_mode`, `vision_model_id`) but that
/// `models add` used to hardcode to `None`. `provider_kind` is repaired on
/// save by `normalize_provider_metadata`, so leaving it out was survivable;
/// `vendor` is NOT — it stays `None` and is read for reasoning-protocol
/// routing (`features/assistant/platform/bridge.rs`), so a CLI-created model
/// routed differently from the same model created in the GUI.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ModelMetadata {
    pub alias: Option<String>,
    pub provider_kind: Option<String>,
    pub vendor: Option<String>,
    pub endpoint_mode: Option<String>,
    pub vision_model_id: Option<String>,
}

/// A `models edit` patch. The double `Option` is the whole point of the type:
/// the outer layer is "was this flag given at all" (`None` = leave the stored
/// value untouched) and the inner layer is the new value, where `None` means
/// the caller asked to clear the field with the literal `none`. Collapsing
/// the two would make `models edit` unable to express "clear the alias"
/// without also being unable to express "leave the alias alone".
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ModelEdit {
    pub preset: Option<ModelPreset>,
    pub name: Option<String>,
    pub model: Option<String>,
    pub base_url: Option<String>,
    pub context_window: Option<Option<u32>>,
    pub max_output: Option<Option<u32>>,
    pub reasoning_effort: Option<Option<String>>,
    pub alias: Option<Option<String>>,
    pub provider_kind: Option<Option<String>>,
    pub vendor: Option<Option<String>>,
    pub endpoint_mode: Option<Option<String>>,
    pub vision_model_id: Option<Option<String>>,
}

impl ModelEdit {
    /// True when no field flag was given. An edit that changes nothing is a
    /// mistyped command, not a successful no-op write: reporting success for
    /// it would tell a script the rotation it asked for had happened.
    fn is_empty(&self) -> bool {
        *self == Self::default()
    }
}

/// A settings key accepted by `settings get` / `settings set`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SettingsKey {
    Theme,
    ColorScheme,
    Language,
    MemoryEnabled,
    NotificationsEnabled,
    NotificationsTaskCompleted,
    SidebarDateGrouping,
    ModeDefaultsWork,
    CodePermissionLastMode,
    AdvancedAllowShell,
    VoiceShortcutEnabled,
    PetEnabled,
}

impl SettingsKey {
    const ALL: &'static [(&'static str, SettingsKey)] = &[
        ("theme", SettingsKey::Theme),
        ("color_scheme", SettingsKey::ColorScheme),
        ("language", SettingsKey::Language),
        ("memory_enabled", SettingsKey::MemoryEnabled),
        ("notifications.enabled", SettingsKey::NotificationsEnabled),
        (
            "notifications.task_completed",
            SettingsKey::NotificationsTaskCompleted,
        ),
        ("sidebar.date_grouping", SettingsKey::SidebarDateGrouping),
        ("mode_defaults.work", SettingsKey::ModeDefaultsWork),
        (
            "code_permission.last_mode",
            SettingsKey::CodePermissionLastMode,
        ),
        ("advanced.allow_shell", SettingsKey::AdvancedAllowShell),
        ("voice_shortcut_enabled", SettingsKey::VoiceShortcutEnabled),
        ("pet.enabled", SettingsKey::PetEnabled),
    ];

    fn parse(raw: &str) -> Result<Self, CliError> {
        Self::ALL
            .iter()
            .find(|(name, _)| *name == raw)
            .map(|(_, key)| *key)
            .ok_or_else(|| {
                CliError::usage(format!(
                    "unknown settings key {raw:?}; valid keys: {}",
                    Self::ALL
                        .iter()
                        .map(|(name, _)| *name)
                        .collect::<Vec<_>>()
                        .join(", ")
                ))
            })
    }

    /// The canonical settings.json spelling of this key, read off [`ALL`]
    /// (every variant is listed exactly once, so the lookup always hits).
    fn name(self) -> &'static str {
        Self::ALL
            .iter()
            .find(|(_, candidate)| *candidate == self)
            .map(|(name, _)| *name)
            .unwrap_or_default()
    }
}

/// A typed `settings set` value, validated at parse time so bad types and
/// values exit with code 2 naming the accepted values.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SettingsValue {
    Theme(Theme),
    ColorScheme(ColorScheme),
    Language(Language),
    Bool(bool),
    /// `plan | yolo | auto | none` (`none` clears the Option; `auto` stores
    /// as the `*_auto` companion flag, never the legacy literal).
    Mode(Option<SerializableMode>),
    /// `true | false | none` (only `advanced.allow_shell`).
    OptionalBool(Option<bool>),
}

/// The CLI's accepted `models add/edit --preset` names. Deliberately
/// narrower than `ModelPreset::as_str`'s full set (`openai_responses` is a
/// GUI-only protocol value, not a `--preset`).
const MODEL_PRESETS: &[(&str, ModelPreset)] = &[
    ("local_vllm", ModelPreset::LocalVllm),
    ("deepseek", ModelPreset::Deepseek),
    ("kimi", ModelPreset::Kimi),
    ("openai_compatible", ModelPreset::OpenaiCompatible),
    ("qwen", ModelPreset::Qwen),
    ("doubao", ModelPreset::Doubao),
    ("minimax", ModelPreset::Minimax),
    ("glm", ModelPreset::Glm),
    ("mimo", ModelPreset::Mimo),
    ("openai", ModelPreset::Openai),
    ("anthropic", ModelPreset::Anthropic),
    ("gemini", ModelPreset::Gemini),
    ("xai", ModelPreset::Xai),
];

/// Round-44 review: every `--api-key-env` value is an environment-variable
/// NAME; the shared shape gate refuses a pasted literal secret at parse
/// time (usage, exit 2) instead of echoing it back from a later not-set
/// error.
fn gate_env_var(value: Option<&str>) -> Result<Option<String>, CliError> {
    match value {
        Some(value) => {
            ensure_env_var_name("--api-key-env", value)?;
            Ok(Some(value.to_owned()))
        }
        None => Ok(None),
    }
}

fn parse_preset(raw: &str) -> Result<ModelPreset, CliError> {
    match MODEL_PRESETS.iter().find(|(name, _)| *name == raw) {
        Some((_, preset)) => Ok(*preset),
        None => Err(CliError::usage(format!(
            "unknown preset {raw:?}; valid presets: {}",
            MODEL_PRESETS
                .iter()
                .map(|(name, _)| *name)
                .collect::<Vec<_>>()
                .join(", ")
        ))),
    }
}

fn parse_reasoning_effort(raw: &str) -> Result<String, CliError> {
    match raw {
        // `auto` is a value the GUI can legitimately hold (the prefs
        // normalizer maps automatic/auto to "auto"); rejecting it would make
        // GUI-created configurations unrepresentable from the CLI.
        "off" | "low" | "medium" | "high" | "max" | "auto" | "automatic" => Ok(raw.to_owned()),
        other => Err(CliError::usage(format!(
            "invalid reasoning effort {other:?}; valid values: off, low, medium, high, max, \
             auto, automatic"
        ))),
    }
}

fn parse_positive_u32(flag: &str, raw: &str) -> Result<u32, CliError> {
    raw.parse::<u32>()
        .ok()
        .filter(|value| *value > 0)
        .ok_or_else(|| CliError::usage(format!("{flag} must be a positive integer")))
}

fn parse_bool(raw: &str) -> Result<bool, CliError> {
    match raw {
        "true" => Ok(true),
        "false" => Ok(false),
        other => Err(CliError::usage(format!(
            "expected true or false, got {other:?}"
        ))),
    }
}

fn parse_mode(raw: &str) -> Result<Option<SerializableMode>, CliError> {
    match raw {
        "plan" => Ok(Some(SerializableMode::Plan)),
        // `auto` is a value the desktop legitimately holds (tri-mode). It is
        // only a SETTER marker here: the settings.json lane vocabulary never
        // stores the `auto` literal - the setter below stores the explicit
        // Auto choice as the `*_auto` companion flag with a None legacy
        // value, mirroring the desktop's `set_mode_default` pair contract.
        "auto" => Ok(Some(SerializableMode::Auto)),
        "yolo" => Ok(Some(SerializableMode::Yolo)),
        "none" => Ok(None),
        other => Err(CliError::usage(format!(
            "expected plan, yolo, auto or none, got {other:?}"
        ))),
    }
}

fn parse_theme(raw: &str) -> Result<Theme, CliError> {
    match raw {
        "genesis" => Ok(Theme::Genesis),
        // Accept the spec's snake_case spelling as an alias of the canonical
        // kebab-case settings.json value.
        "liquid-light" | "liquid_light" => Ok(Theme::LiquidLight),
        "liquid-dark" | "liquid_dark" => Ok(Theme::LiquidDark),
        other => Err(CliError::usage(format!(
            "invalid theme {other:?}; valid values: genesis, liquid-light, liquid-dark"
        ))),
    }
}

fn parse_color_scheme(raw: &str) -> Result<ColorScheme, CliError> {
    match raw {
        "light" => Ok(ColorScheme::Light),
        "dark" => Ok(ColorScheme::Dark),
        "system" => Ok(ColorScheme::System),
        other => Err(CliError::usage(format!(
            "invalid color scheme {other:?}; valid values: light, dark, system"
        ))),
    }
}

fn parse_language(raw: &str) -> Result<Language, CliError> {
    match raw {
        "zh-Hans" => Ok(Language::ZhHans),
        "en" => Ok(Language::En),
        "ja" => Ok(Language::Ja),
        other => Err(CliError::usage(format!(
            "invalid language {other:?}; valid values: zh-Hans, en, ja"
        ))),
    }
}

fn parse_search_provider(raw: &str) -> Result<SearchProvider, CliError> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "bing" => Ok(SearchProvider::Bing),
        "metaso" => Ok(SearchProvider::Metaso),
        "bocha" => Ok(SearchProvider::Bocha),
        "baidu" => Ok(SearchProvider::Baidu),
        "tavily" => Ok(SearchProvider::Tavily),
        other => Err(CliError::usage(format!(
            "unsupported search provider {other:?}; valid providers: bing, metaso, bocha, baidu, tavily"
        ))),
    }
}

/// The wire protocol a `models discover` run speaks. Named after the GUI
/// command's `DiscoveryProtocol` (`core::endpoint_discovery`); the app-private
/// module is not exported through `pinvou3_lib`, so the CLI carries its own
/// equivalent — the variants and their preset/wire mapping are the shared
/// contract, pinned by tests on both sides.
/// `pub` for the same reason as `SettingsKey`: the payload type of a `pub`
/// command variant must not be more private than the variant.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DiscoveryProtocol {
    /// OpenAI-compatible `GET {base}/models` (the default; also the ladder
    /// every loopback/private endpoint walks).
    OpenAiCompatible,
    /// Anthropic `/v1/models` with `x-api-key` + `anthropic-version`.
    Anthropic,
    /// Gemini native `GET {root}/v1beta/models` with `x-goog-api-key`.
    Gemini,
}

/// The frozen preset → protocol mapping (spec §2.1/§2.2): only the two
/// native-protocol presets divert; every OpenAI-family preset — including
/// `local_vllm` and the vendor endpoints (`glm` `/paas/v4`, Ark `/api/v3`,
/// gemini's OpenAI-compatible surface) — walks the OpenAI-compatible ladder
/// through `models_probe_url`, which never invents a `/v1` segment.
fn protocol_for_preset(preset: ModelPreset) -> DiscoveryProtocol {
    match preset {
        ModelPreset::Anthropic => DiscoveryProtocol::Anthropic,
        ModelPreset::Gemini => DiscoveryProtocol::Gemini,
        // OpenaiResponses exists only in the GUI's full preset set, not in
        // the CLI's `--preset` table; the catch-all keeps the mapping total
        // over the shared enum either way.
        _ => DiscoveryProtocol::OpenAiCompatible,
    }
}

/// The frozen wire → protocol mapping (the ACP provider wires). `responses`
/// joins the OpenAI-compatible family: the GUI's wire mapping treats the
/// responses wire (and everything unknown) as OpenAI-compatible, and an ACP
/// provider configured on that wire must reach the same ladder here. The CLI
/// stays STRICTER than the GUI about unknown wires on purpose — a typo on the
/// command line should be a usage error, not a silently different protocol.
fn protocol_for_wire(wire: &str) -> Option<DiscoveryProtocol> {
    match wire.trim().to_ascii_lowercase().as_str() {
        "anthropic" => Some(DiscoveryProtocol::Anthropic),
        "openai" | "kimi" | "responses" => Some(DiscoveryProtocol::OpenAiCompatible),
        _ => None,
    }
}

/// The `--wire` spellings `models discover` accepts, with their mapping.
fn parse_discover_wire(raw: &str) -> Result<DiscoveryProtocol, CliError> {
    protocol_for_wire(raw).ok_or_else(|| {
        CliError::usage(format!(
            "invalid wire {raw:?}; valid wires: anthropic, openai, kimi, responses"
        ))
    })
}

/// Which protocol one `models discover` run speaks: the preset wins when both
/// flags are given (the GUI command's own precedence — a preset names a full
/// provider configuration, a wire only its protocol family), and neither
/// means the OpenAI-compatible default.
fn resolve_discovery_protocol(
    preset: Option<ModelPreset>,
    wire: Option<DiscoveryProtocol>,
) -> DiscoveryProtocol {
    preset
        .map(protocol_for_preset)
        .or(wire)
        .unwrap_or(DiscoveryProtocol::OpenAiCompatible)
}

/// Typed value for one settings key; rejects type/value mismatches with a
/// usage error naming the accepted values.
fn parse_settings_value(key: SettingsKey, raw: &str) -> Result<SettingsValue, CliError> {
    let usage = |expected: &str| {
        CliError::usage(format!(
            "invalid value {raw:?} for {}; expected {expected}",
            key.name()
        ))
    };
    match key {
        SettingsKey::Theme => parse_theme(raw).map(SettingsValue::Theme),
        SettingsKey::ColorScheme => parse_color_scheme(raw).map(SettingsValue::ColorScheme),
        SettingsKey::Language => parse_language(raw).map(SettingsValue::Language),
        SettingsKey::MemoryEnabled
        | SettingsKey::NotificationsEnabled
        | SettingsKey::NotificationsTaskCompleted
        | SettingsKey::SidebarDateGrouping
        | SettingsKey::VoiceShortcutEnabled
        | SettingsKey::PetEnabled => parse_bool(raw)
            .map(SettingsValue::Bool)
            .map_err(|_| usage("true | false")),
        SettingsKey::ModeDefaultsWork | SettingsKey::CodePermissionLastMode => parse_mode(raw)
            .map(SettingsValue::Mode)
            .map_err(|_| usage("plan | yolo | auto | none")),
        SettingsKey::AdvancedAllowShell => parse_optional_bool(raw)
            .map(SettingsValue::OptionalBool)
            .map_err(|_| usage("true | false | none")),
    }
}

fn parse_optional_bool(raw: &str) -> Result<Option<bool>, CliError> {
    match raw {
        "none" => Ok(None),
        other => parse_bool(other).map(Some),
    }
}

/// Parsed `--flag value` / boolean `--flag` options for one subcommand.
struct Options {
    label: String,
    values: BTreeMap<String, String>,
    flags: Vec<String>,
    positionals: Vec<String>,
}

fn parse_options(
    family: &str,
    subcommand: &str,
    rest: &[String],
    value_flags: &[&str],
    flag_flags: &[&str],
) -> Result<Options, CliError> {
    let label = format!("pinvou {family} {subcommand}");
    let mut values = BTreeMap::new();
    let mut flags = Vec::new();
    let mut positionals = Vec::new();
    let mut index = 0;
    while index < rest.len() {
        let argument = &rest[index];
        if let Some(name) = argument.strip_prefix("--") {
            if value_flags.contains(&name) {
                // An empty value is a missing value, not a value that happens
                // to be empty: `--name "$UNSET"` is how the shell spells
                // "this argument was never computed". `support::parse_family_flags`
                // has always refused it; `models` did not, so `--name ""`
                // reached the store and `--api-key-env ""` reached
                // `std::env::var("")` — each failing later with a message
                // about the store or the environment rather than about the
                // command line. Refusing here keeps all three parsers
                // (support.rs, models.rs, memory.rs) on one contract.
                let value = rest
                    .get(index + 1)
                    .filter(|value| !value.is_empty())
                    .ok_or_else(|| CliError::usage(format!("--{name} requires a value")))?;
                if value.starts_with("--") {
                    // `--api-key-env --set-active` would otherwise consume
                    // the flag name as its value and fail later with a
                    // confusing host error. The pasted token is NOT echoed
                    // (round-48 review): a user who pasted a literal secret
                    // into a value flag must not have it echoed to stderr
                    // by the module's own never-echo doctrine.
                    return Err(CliError::usage(format!(
                        "--{name} requires a value (got another flag, not a value)"
                    )));
                }
                if values.insert(name.to_owned(), value.clone()).is_some() {
                    return Err(CliError::usage(format!(
                        "--{name} was given more than once"
                    )));
                }
                index += 2;
            } else if flag_flags.contains(&name) {
                // Duplicate boolean flags are usage errors, like duplicate
                // value flags above and every `support::parse_family_flags`
                // family (`models remove X --yes --yes` must exit 2).
                if flags.iter().any(|candidate| candidate == name) {
                    return Err(CliError::usage(format!(
                        "--{name} was given more than once"
                    )));
                }
                flags.push(name.to_owned());
                index += 1;
            } else {
                // An unknown `--flag=value` token (`--api-key=sk-...`, the
                // way a pasted secret arrives) must be reported by its FLAG
                // name only: everything from the `=` on is the caller's own
                // text, and echoing it back would write a secret into the
                // terminal — the same never-echo doctrine the value-flag and
                // stray-positional refusals above follow.
                let spelled = name.split_once('=').map(|(flag, _)| flag).unwrap_or(name);
                return Err(CliError::usage(format!(
                    "unknown option --{spelled} for {label}"
                )));
            }
        } else {
            positionals.push(argument.clone());
            index += 1;
        }
    }
    Ok(Options {
        label,
        values,
        flags,
        positionals,
    })
}

impl Options {
    fn has(&self, name: &str) -> bool {
        self.flags.iter().any(|candidate| candidate == name)
    }

    fn value(&self, name: &str) -> Option<&str> {
        self.values.get(name).map(String::as_str)
    }

    fn required(&self, name: &str) -> Result<&str, CliError> {
        self.value(name)
            .ok_or_else(|| CliError::usage(format!("--{name} is required")))
    }

    fn exactly_one_positional(&self) -> Result<String, CliError> {
        self.exactly_one_positional_named("an id")
    }

    /// Same gate with an explicit noun phrase (article included): the
    /// search-test lane's positional is a provider name, and "takes one id"
    /// read as self-contradicting there.
    fn exactly_one_positional_named(&self, noun: &str) -> Result<String, CliError> {
        match self.positionals.len() {
            // `label` already names the subcommand ("pinvou models remove"),
            // so the message needs no extra noun.
            1 => Ok(self.positionals[0].clone()),
            0 => Err(CliError::usage(format!("{} requires {noun}", self.label))),
            n => Err(CliError::usage(format!(
                "{} takes just {noun}, got {n}",
                self.label
            ))),
        }
    }

    /// Option-only subcommands must not silently drop stray tokens
    /// (`settings search set junk --provider metaso` is a typo, not a
    /// value). The message reports the COUNT only, never the tokens: a
    /// positional here is usually a pasted secret meant for an interactive
    /// prompt, and echoing it back would write it into the terminal.
    fn reject_stray_positionals(&self) -> Result<(), CliError> {
        if self.positionals.is_empty() {
            Ok(())
        } else {
            Err(CliError::usage(format!(
                "{} takes no positional arguments (got {})",
                self.label,
                self.positionals.len()
            )))
        }
    }

    /// The count-free companion of [`Self::reject_stray_positionals`] for
    /// subcommands that take nothing but options.
    fn ensure_no_positionals(&self) -> Result<(), CliError> {
        if self.positionals.is_empty() {
            Ok(())
        } else {
            Err(CliError::usage(format!(
                "{} takes no arguments",
                self.label
            )))
        }
    }
}

const MODELS_USAGE: &str =
    "usage: pinvou models <list|add|edit|remove|use|show|test|probe-local|discover>";
/// `settings get` without a key is documented as always-JSON right in the
/// usage text. `--output` is a global flag, so it is accepted on every
/// subcommand and a reader could reasonably expect `--output human` to change
/// the whole-settings dump; it does not, because that payload is the nested
/// `UserPrefs` document and there is no meaningful `key = value` rendering of
/// it. Saying so here turns a flag that looks ignored into a stated contract.
const SETTINGS_USAGE: &str = "usage: pinvou settings <get|set|search>; search subcommands: \
list|set|test; note: `settings get` without a key always prints JSON regardless of --output";

/// The `models discover` flag surface and exit-code contract. It is embedded
/// ONLY in the two `--base-url` refusals (missing or malformed); the
/// `--wire`/`--preset` value errors carry just their own message naming the
/// valid values. The exit codes stay inside the CLI's documented 0/1/2
/// contract (`support::emit_report`): the three failure statuses share
/// exit 1 and are distinguished by the `status` field the command always
/// prints — a fourth exit code would break every script that branches on
/// the family-wide 0/1/2 table for a distinction the JSON row already
/// carries. The usage text also spells out the one exit-1 shape WITHOUT a
/// status field: a failed `--api-key-env` (unset / non-UTF-8 / empty) is an
/// `Err` the runner prints to stderr, leaving stdout empty, so a script
/// that only parses stdout knows there is nothing to parse.
const DISCOVER_USAGE: &str = "usage: pinvou models discover --base-url <url> [--api-key-env V] \
[--preset <name>] [--wire <anthropic|openai|kimi|responses>] [--json]\nexit codes: 0 listed (an \
empty list is still listed), 1 auth_required | unsupported | error (see the status field) or a \
failed --api-key-env (message on stderr, stdout empty — no status field to parse), 2 usage";

pub fn parse(values: &[String]) -> Result<ModelsCommand, CliError> {
    let family = values[0].as_str();
    let subcommand = values.get(1).cloned().ok_or_else(|| {
        CliError::usage(if family == "settings" {
            SETTINGS_USAGE.to_owned()
        } else {
            MODELS_USAGE.to_owned()
        })
    })?;
    let rest = values.get(2..).unwrap_or_default();
    match (family, subcommand.as_str()) {
        ("models", "list") => {
            let options = parse_options("models", "list", rest, &[], &[])?;
            options.ensure_no_positionals()?;
            Ok(ModelsCommand::List)
        }
        ("models", "add") => parse_add(rest),
        ("models", "edit") => parse_edit(rest),
        ("models", "remove") => {
            let options = parse_options("models", "remove", rest, &[], &["yes"])?;
            Ok(ModelsCommand::Remove {
                id: options.exactly_one_positional()?,
                yes: options.has("yes"),
            })
        }
        ("models", "use") => {
            let options = parse_options("models", "use", rest, &[], &[])?;
            Ok(ModelsCommand::Use {
                id: options.exactly_one_positional()?,
            })
        }
        ("models", "show") => {
            let options = parse_options("models", "show", rest, &[], &["reveal-key"])?;
            Ok(ModelsCommand::Show {
                id: options.exactly_one_positional()?,
                reveal_key: options.has("reveal-key"),
            })
        }
        ("models", "test") => {
            let options = parse_options("models", "test", rest, &[], &[])?;
            Ok(ModelsCommand::Test {
                id: options.exactly_one_positional()?,
            })
        }
        ("models", "probe-local") => {
            let options = parse_options(
                "models",
                "probe-local",
                rest,
                &["url", "api-key-env", "model"],
                &[],
            )?;
            options.ensure_no_positionals()?;
            let url = options.value("url").map(str::to_owned);
            let model_id = options.value("model").map(str::to_owned);
            if model_id.is_some() && options.value("api-key-env").is_some() {
                return Err(CliError::usage("use only one of --model or --api-key-env"));
            }
            // Without `--url` the target IS the active model's own endpoint
            // and its own stored credential is already used; naming a
            // different model there would send that model's key to another
            // model's endpoint — the leak the GUI's own `saved_model_for_probe`
            // comment refuses to allow.
            if model_id.is_some() && url.is_none() {
                return Err(CliError::usage(
                    "--model only applies with --url; without --url the active model's own \
                     credential is used",
                ));
            }
            let api_key_env = gate_env_var(options.value("api-key-env"))?;
            Ok(ModelsCommand::ProbeLocal {
                url,
                api_key_env,
                model_id,
            })
        }
        ("models", "discover") => {
            let options = parse_options(
                "models",
                "discover",
                rest,
                &["base-url", "api-key-env", "preset", "wire"],
                &["json"],
            )?;
            // Option-only subcommand: a stray positional here is usually a
            // pasted secret meant for a prompt, so the refusal reports the
            // COUNT only (the same rule `settings search set` applies) and
            // never echoes the tokens.
            options.reject_stray_positionals()?;
            // The one required flag gets the full usage block, like the
            // benchmark family's unknown-command error: everything else the
            // command accepts (and the exit-code table) is one line away.
            let base_url = match options.value("base-url") {
                Some(raw) => parse_text_value("base-url", raw, "empty")?,
                None => {
                    return Err(CliError::usage(format!(
                        "pinvou models discover requires --base-url <url>\n{DISCOVER_USAGE}"
                    )));
                }
            };
            let preset = opt_flag(&options, "preset", parse_preset)?;
            let wire = opt_flag(&options, "wire", parse_discover_wire)?;
            Ok(ModelsCommand::Discover {
                base_url,
                // Same credential entry as probe-local: the flag names an
                // environment VARIABLE, and `gate_env_var` refuses a pasted
                // literal secret at parse time (usage, exit 2, the value
                // never echoed) — a literal on argv rides the shell history
                // and the process list. The variable is read only when the
                // command runs; the keyless (empty-key) case is spelled by
                // omitting the flag, so `Some` here is always a non-empty
                // NAME (`parse_options` refuses an empty or `--` value).
                api_key_env: gate_env_var(options.value("api-key-env"))?,
                preset,
                wire,
                json: options.has("json"),
            })
        }
        ("settings", "get") => {
            let options = parse_options("settings", "get", rest, &[], &[])?;
            let key = match options.positionals.len() {
                0 => None,
                1 => Some(SettingsKey::parse(&options.positionals[0])?),
                n => {
                    return Err(CliError::usage(format!(
                        "pinvou settings get takes at most one key, got {n}"
                    )));
                }
            };
            Ok(ModelsCommand::SettingsGet { key })
        }
        ("settings", "set") => {
            let options = parse_options("settings", "set", rest, &[], &[])?;
            if options.positionals.len() != 2 {
                return Err(CliError::usage("usage: pinvou settings set <key> <value>"));
            }
            let key = SettingsKey::parse(&options.positionals[0])?;
            let value = parse_settings_value(key, &options.positionals[1])?;
            Ok(ModelsCommand::SettingsSet { key, value })
        }
        ("settings", "search") => parse_search(rest),
        ("models", _) => Err(CliError::usage(MODELS_USAGE)),
        ("settings", _) => Err(CliError::usage(SETTINGS_USAGE)),
        _ => unreachable!("dispatcher only routes models/settings tokens here"),
    }
}

/// `provider_kind` is not free-form: the prefs layer only recognizes these
/// three (`MODEL_PROVIDER_KIND_*`), and `normalize_provider_metadata` rewrites
/// anything else. Rejecting an unrecognized spelling at parse time reports the
/// typo instead of silently storing a value the next save discards.
fn parse_provider_kind(raw: &str) -> Result<String, CliError> {
    let trimmed = raw.trim();
    if trimmed == MODEL_PROVIDER_KIND_OFFICIAL_API
        || trimmed == MODEL_PROVIDER_KIND_CUSTOM
        || trimmed == MODEL_PROVIDER_KIND_CODING_PLAN
    {
        return Ok(trimmed.to_owned());
    }
    Err(CliError::usage(format!(
        "invalid provider kind {raw:?}; valid values: {MODEL_PROVIDER_KIND_OFFICIAL_API}, \
         {MODEL_PROVIDER_KIND_CUSTOM}, {MODEL_PROVIDER_KIND_CODING_PLAN}"
    )))
}

/// Trims a text flag value and refuses a whitespace-only one, reported at
/// parse time so it exits 2 with the flag named. `word` carries the noun the
/// message uses (`blank`, `empty`) so each call site keeps its exact former
/// wording: a free-form metadata value must not be stored as whitespace (the
/// prefs normalizer maps a blank `vendor` / `endpoint_mode` back to `None`,
/// so accepting one would report a write that the next save undoes), and an
/// identity field matches what `models add` rejects in `add()` ("--name,
/// --model and --base-url must not be empty").
fn parse_text_value(flag: &str, raw: &str, word: &str) -> Result<String, CliError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(CliError::usage(format!("--{flag} must not be {word}")));
    }
    Ok(trimmed.to_owned())
}

/// Reads the five optional GUI-form metadata fields off a parsed option set.
fn parse_metadata(options: &Options) -> Result<ModelMetadata, CliError> {
    Ok(ModelMetadata {
        alias: opt_flag_text(options, "alias", "blank")?,
        provider_kind: opt_flag(options, "provider-kind", parse_provider_kind)?,
        vendor: opt_flag_text(options, "vendor", "blank")?,
        endpoint_mode: opt_flag_text(options, "endpoint-mode", "blank")?,
        vision_model_id: opt_flag_text(options, "vision-model-id", "blank")?,
    })
}

/// The value flags `models add` and `models edit` accept — the eight
/// identity/credential/sizing flags followed by the five GUI-form metadata
/// flags (`alias`, `provider-kind`, `vendor`, `endpoint-mode`,
/// `vision-model-id`) — so the two commands can never accept different
/// spellings of the same field.
const MODEL_VALUE_FLAGS: &[&str] = &[
    "preset",
    "name",
    "model",
    "base-url",
    "api-key-env",
    "context-window",
    "max-output",
    "reasoning-effort",
    "alias",
    "provider-kind",
    "vendor",
    "endpoint-mode",
    "vision-model-id",
];

fn parse_add(rest: &[String]) -> Result<ModelsCommand, CliError> {
    let options = parse_options(
        "models",
        "add",
        rest,
        MODEL_VALUE_FLAGS,
        &["api-key-stdin", "set-active"],
    )?;
    options.ensure_no_positionals()?;
    if options.value("api-key-env").is_some() && options.has("api-key-stdin") {
        return Err(CliError::usage(
            "use only one of --api-key-env or --api-key-stdin",
        ));
    }
    let context_window = opt_flag(&options, "context-window", |raw: &str| {
        parse_positive_u32("--context-window", raw)
    })?;
    let max_output = opt_flag(&options, "max-output", |raw: &str| {
        parse_positive_u32("--max-output", raw)
    })?;
    let reasoning_effort = opt_flag(&options, "reasoning-effort", parse_reasoning_effort)?;
    Ok(ModelsCommand::Add(AddModel {
        preset: parse_preset(options.required("preset")?)?,
        name: options.required("name")?.trim().to_owned(),
        model: options.required("model")?.trim().to_owned(),
        base_url: options.required("base-url")?.trim().to_owned(),
        api_key_env: gate_env_var(options.value("api-key-env"))?,
        api_key_stdin: options.has("api-key-stdin"),
        context_window,
        max_output,
        reasoning_effort,
        metadata: parse_metadata(&options)?,
        set_active: options.has("set-active"),
    }))
}

/// The literal that clears an optional field on `models edit`. Reusing the
/// spelling `settings set` already uses for its clearable keys
/// (`mode_defaults.work none`, `advanced.allow_shell none`) keeps one word
/// meaning one thing across the two families. The consequence is stated in
/// the usage text: a field whose intended value is literally `none` cannot be
/// set from `models edit` — none of these fields (a vendor id, an endpoint
/// mode, an `m_`-prefixed model id) has such a value, and an alias that needs
/// it can be written from the GUI form.
const EDIT_CLEAR_LITERAL: &str = "none";

/// Reads one clearable value flag into the [`ModelEdit`] double-`Option`:
/// absent -> `None`, the clear literal -> `Some(None)`, otherwise
/// `Some(Some(parsed))`.
fn parse_clearable<T>(
    options: &Options,
    flag: &str,
    parse: impl Fn(&str) -> Result<T, CliError>,
) -> Result<Option<Option<T>>, CliError> {
    match options.value(flag) {
        None => Ok(None),
        Some(raw) if raw.trim() == EDIT_CLEAR_LITERAL => Ok(Some(None)),
        Some(raw) => parse(raw).map(|value| Some(Some(value))),
    }
}

/// Reads one single-`Option` value flag: absent -> `None`, present ->
/// `Some(parse(raw)?)`. The non-clearable companion of [`parse_clearable`],
/// shared by `models add`, `parse_metadata` and the four identity fields of
/// `models edit`.
fn opt_flag<T>(
    options: &Options,
    flag: &str,
    parse: impl Fn(&str) -> Result<T, CliError>,
) -> Result<Option<T>, CliError> {
    match options.value(flag) {
        Some(raw) => parse(raw).map(Some),
        None => Ok(None),
    }
}

/// [`opt_flag`] over [`parse_text_value`]: the caller names the flag and the
/// noun its refusal message uses; building that closure here keeps every call
/// site to one line.
fn opt_flag_text(options: &Options, flag: &str, word: &str) -> Result<Option<String>, CliError> {
    opt_flag(options, flag, |raw: &str| parse_text_value(flag, raw, word))
}

/// The clearable companion of [`opt_flag_text`], for `models edit` fields the
/// literal `none` clears.
fn clearable_flag_text(
    options: &Options,
    flag: &str,
    word: &str,
) -> Result<Option<Option<String>>, CliError> {
    parse_clearable(options, flag, |raw: &str| parse_text_value(flag, raw, word))
}

fn parse_edit(rest: &[String]) -> Result<ModelsCommand, CliError> {
    let options = parse_options(
        "models",
        "edit",
        rest,
        MODEL_VALUE_FLAGS,
        &["api-key-stdin", "clear-api-key", "set-active", "yes"],
    )?;
    let id = options.exactly_one_positional()?;
    let api_key_env = gate_env_var(options.value("api-key-env"))?;
    let api_key_stdin = options.has("api-key-stdin");
    let clear_api_key = options.has("clear-api-key");
    // Three mutually exclusive credential intents; accepting two would leave
    // the stored secret's fate decided by evaluation order.
    if [api_key_env.is_some(), api_key_stdin, clear_api_key]
        .iter()
        .filter(|given| **given)
        .count()
        > 1
    {
        return Err(CliError::usage(
            "use only one of --api-key-env, --api-key-stdin or --clear-api-key",
        ));
    }
    let changes = ModelEdit {
        preset: opt_flag(&options, "preset", parse_preset)?,
        // The three identity fields are not clearable: a model with no name,
        // wire model or base_url is not a model. `--name none` therefore
        // stores the literal, like `models add` would.
        name: opt_flag_text(&options, "name", "empty")?,
        model: opt_flag_text(&options, "model", "empty")?,
        base_url: opt_flag_text(&options, "base-url", "empty")?,
        context_window: parse_clearable(&options, "context-window", |raw: &str| {
            parse_positive_u32("--context-window", raw)
        })?,
        max_output: parse_clearable(&options, "max-output", |raw: &str| {
            parse_positive_u32("--max-output", raw)
        })?,
        reasoning_effort: parse_clearable(&options, "reasoning-effort", parse_reasoning_effort)?,
        alias: clearable_flag_text(&options, "alias", "blank")?,
        provider_kind: parse_clearable(&options, "provider-kind", parse_provider_kind)?,
        vendor: clearable_flag_text(&options, "vendor", "blank")?,
        endpoint_mode: clearable_flag_text(&options, "endpoint-mode", "blank")?,
        vision_model_id: clearable_flag_text(&options, "vision-model-id", "blank")?,
    };
    if changes.is_empty()
        && api_key_env.is_none()
        && !api_key_stdin
        && !clear_api_key
        && !options.has("set-active")
    {
        return Err(CliError::usage(
            "pinvou models edit <id> requires at least one of --preset, --name, --model, \
             --base-url, --context-window, --max-output, --reasoning-effort, --alias, \
             --provider-kind, --vendor, --endpoint-mode, --vision-model-id, --api-key-env, \
             --api-key-stdin, --clear-api-key or --set-active",
        ));
    }
    // A model cannot be its own vision fallback (the GUI form drops
    // `visionModelId === id` before saving): the routing lookup would
    // resolve straight back to the model that could not see the image. This is
    // decidable from argv alone (both values are right here), so it is a usage
    // error rather than the Failed-class check `require_known_vision_model`
    // applies to an id that merely does not exist.
    if changes.vision_model_id.as_ref().and_then(Option::as_ref) == Some(&id) {
        return Err(CliError::usage(
            "pinvou models edit: --vision-model-id must name a different model \
             than the one being edited",
        ));
    }
    Ok(ModelsCommand::Edit(EditModel {
        id,
        changes: Box::new(changes),
        api_key_env,
        api_key_stdin,
        clear_api_key,
        yes: options.has("yes"),
        set_active: options.has("set-active"),
    }))
}

fn parse_search(rest: &[String]) -> Result<ModelsCommand, CliError> {
    let search_subcommand = rest
        .first()
        .cloned()
        .ok_or_else(|| CliError::usage("usage: pinvou settings search <list|set|test>"))?;
    let rest = rest.get(1..).unwrap_or_default();
    match search_subcommand.as_str() {
        "list" => {
            let options = parse_options("settings", "search list", rest, &[], &[])?;
            options.ensure_no_positionals()?;
            Ok(ModelsCommand::SearchList)
        }
        "set" => {
            let options = parse_options(
                "settings",
                "search set",
                rest,
                &["provider", "api-key-env"],
                &["clear", "yes"],
            )?;
            options.reject_stray_positionals()?;
            if options.has("clear") && options.value("api-key-env").is_some() {
                return Err(CliError::usage("use only one of --api-key-env or --clear"));
            }
            Ok(ModelsCommand::SearchSet {
                provider: parse_search_provider(options.required("provider")?)?,
                api_key_env: gate_env_var(options.value("api-key-env"))?,
                clear: options.has("clear"),
                yes: options.has("yes"),
            })
        }
        "test" => {
            let options = parse_options("settings", "search test", rest, &[], &[])?;
            let provider = options.exactly_one_positional_named("a provider id")?;
            Ok(ModelsCommand::SearchTest {
                provider: parse_search_provider(&provider)?,
            })
        }
        _ => Err(CliError::usage(
            "usage: pinvou settings search <list|set|test>",
        )),
    }
}

/// The production entry point for `ModelsCommand`; testability lives on the
/// private generic command fns (`list`, `add`, `edit`, ...), which take the
/// credential store as a parameter, not on this entry point.
pub fn execute(command: ModelsCommand, output: OutputMode) -> Result<CliOutcome, CliError> {
    let store = SystemCredentialStore::new();
    // Every subcommand reads or writes the settings store / credential store
    // under the product data root; a relative PINVOU3_HOME would silently
    // resolve against the cwd.
    crate::support::sandbox_home()?;
    let outcome = match command {
        ModelsCommand::List => list(&store, output),
        ModelsCommand::Add(spec) => add(&store, spec, output),
        ModelsCommand::Edit(spec) => edit(&store, spec, output),
        ModelsCommand::Remove { id, yes } => remove(&store, &id, yes, output),
        ModelsCommand::Use { id } => use_model(&id, output),
        ModelsCommand::Show { id, reveal_key } => show(&store, &id, reveal_key, output),
        ModelsCommand::Test { id } => test_connection(&store, &id, output),
        ModelsCommand::ProbeLocal {
            url,
            api_key_env,
            model_id,
        } => probe_local(
            &store,
            url.as_deref(),
            api_key_env.as_deref(),
            model_id.as_deref(),
            output,
        ),
        ModelsCommand::Discover {
            base_url,
            api_key_env,
            preset,
            wire,
            json,
        } => discover(
            &base_url,
            api_key_env.as_deref(),
            preset,
            wire,
            json,
            output,
        ),
        ModelsCommand::SettingsGet { key } => settings_get(&store, key, output),
        ModelsCommand::SettingsSet { key, value } => settings_set(key, value, output),
        ModelsCommand::SearchList => search_list(&store, output),
        ModelsCommand::SearchSet {
            provider,
            api_key_env,
            clear,
            yes,
        } => search_set(&store, provider, &api_key_env, clear, yes, output),
        ModelsCommand::SearchTest { provider } => search_test(&store, provider, output),
    };
    // Round-47 review: the store's keyring-failure fallback reports through
    // the `log` facade, which no CLI binary installs — so on a headless box
    // an API key could land in the plaintext file fallback with no terminal
    // notice at all. Surface it once per process, after the command (the
    // note writes stderr; stdout JSON stays parseable).
    let fallbacks = store.os_keyring_fallback_services();
    if !fallbacks.is_empty() {
        crate::note!(
            "pinvou: warning: the OS keyring was unreachable for {}; credential \
             storage used the plaintext file fallback on disk",
            fallbacks.join(", ")
        );
    }
    outcome
}

/// Read-latest-prefs the same way the GUI's `refresh_safe_prefs` does:
/// normalize metadata, re-read credential states from the credential store
/// and strip plaintext keys before anything is rendered. Models without a
/// `credential_ref` never touch the credential backend.
fn safe_prefs<S: CredentialStore>(store: &S) -> UserPrefs {
    let mut prefs = UserPrefs::load();
    prefs.normalize_saved_model_metadata();
    prefs.refresh_credential_states_with_store(store);
    prefs.sanitize_plaintext_api_keys();
    prefs
}

/// Plain prefs load for the probe lanes (`models test`, `probe-local`): their
/// rows render only ok/code/detail/http_status — no credential_state — so the
/// all-models keychain refresh `safe_prefs` performs (one `get` per stored
/// credential) buys nothing here; the one key they need is resolved
/// explicitly afterwards. These lanes deliberately keep the persisting
/// `UserPrefs::load()` (round-39 review): self-heal parity with the GUI's own
/// read lanes, which also quarantine a corrupt settings.json on load — the
/// read-side effect docs/pinvou-cli.md discloses for this family.
fn plain_prefs() -> UserPrefs {
    let mut prefs = UserPrefs::load();
    prefs.normalize_saved_model_metadata();
    prefs.sanitize_plaintext_api_keys();
    prefs
}

/// One `models list`/`show` JSON row. Field names are the GUI's
/// `ModelListItem` DTO (a flatten of `SavedModel`), so a script can read
/// back every field `models add`/`edit` accepts without maintaining a
/// second key map: `alias`/`provider_kind`/`vendor`/`endpoint_mode`/
/// `vision_model_id` are CLI-writable, and the token fields keep the
/// GUI's `*_tokens` names. Secret material stays out (`has_secret`/
/// `credential_state` only), and the GUI-only presentation fields
/// (`readonly`/`system`/`kind`, `image_capability_override`) stay
/// GUI-side. `auth_mode` is a posture flag (round-5 review), not secret
/// material: without it a declared record's credential-free probe
/// behavior has no visible cause.
fn model_entry_json(model: &SavedModel, active_id: Option<&str>) -> serde_json::Value {
    serde_json::json!({
        "id": model.id,
        "name": model.name,
        "alias": model.alias,
        "preset": model.preset.as_str(),
        "model": model.model,
        "base_url": model.base_url,
        "provider_kind": model.provider_kind,
        "vendor": model.vendor,
        "endpoint_mode": model.endpoint_mode,
        "auth_mode": model.auth_mode,
        "vision_model_id": model.vision_model_id,
        "context_window_tokens": model.context_window_tokens,
        "max_output_tokens": model.max_output_tokens,
        "reasoning_effort": model.reasoning_effort,
        "active": active_id == Some(model.id.as_str()),
        "has_secret": model.has_secret,
        "credential_state": model.credential_state,
    })
}

fn optional_u32(value: Option<u32>) -> String {
    value.map_or_else(|| "none".to_owned(), |tokens| tokens.to_string())
}

fn list<S: CredentialStore>(store: &S, output: OutputMode) -> Result<CliOutcome, CliError> {
    let prefs = safe_prefs(store);
    let active_id = prefs.active_model().map(|model| model.id.as_str());
    let models = &prefs.advanced.saved_models;
    let entries: Vec<serde_json::Value> = models
        .iter()
        .map(|model| model_entry_json(model, active_id))
        .collect();
    let human = models
        .iter()
        .map(|model| {
            let marker = if active_id == Some(model.id.as_str()) {
                "*"
            } else {
                "-"
            };
            // Every untrusted cell goes through `collapse_control_characters`:
            // `models add --name $'ok\n*m_fake\tEvil'` would otherwise inject
            // a line indistinguishable from a real active-model row (the
            // `.trim()` in `parse_add` only strips the edges). Same hygiene
            // the `sessions`, `projects` and `code` rows apply; JSON output
            // still carries the original untouched.
            format!(
                "{marker}{}\t{}\t{}\t{}\t{}\tcontext_window={}\tmax_output={}\treasoning_effort={}\thas_secret={}\tcredential_state={}",
                collapse_control_characters(&model.id),
                collapse_control_characters(&model.name),
                model.preset.as_str(),
                collapse_control_characters(&model.model),
                collapse_control_characters(&model.base_url),
                optional_u32(model.context_window_tokens),
                optional_u32(model.max_output_tokens),
                collapse_control_characters(
                    model.reasoning_effort.as_deref().unwrap_or("default")
                ),
                model.has_secret,
                credential_state_str(model.credential_state),
            )
        })
        .collect::<Vec<_>>()
        .join("\n");
    let text = render(output, human, &serde_json::json!({ "models": entries }));
    Ok(success(text))
}

/// New model id using the GUI's scheme (`m_` + epoch-millis base36 + a short
/// random suffix); the random suffix is derived from sub-second nanos plus a
/// process-local counter to avoid a new dependency.
fn new_model_id() -> String {
    use std::sync::atomic::{AtomicU64, Ordering};
    static SEQUENCE: AtomicU64 = AtomicU64::new(0);
    let elapsed = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default();
    let millis = elapsed.as_millis() as u64;
    let salt =
        ((elapsed.subsec_nanos() as u64) << 8) | (SEQUENCE.fetch_add(1, Ordering::Relaxed) & 0xff);
    format!("m_{}{}", to_base36(millis), to_base36(salt))
}

fn to_base36(mut value: u64) -> String {
    const DIGITS: &[u8] = b"0123456789abcdefghijklmnopqrstuvwxyz";
    let mut out = Vec::new();
    loop {
        out.push(DIGITS[(value % 36) as usize]);
        value /= 36;
        if value == 0 {
            break;
        }
    }
    out.reverse();
    String::from_utf8(out).unwrap_or_default()
}

/// The exact bytes a secret is written to the credential store under — the
/// single normalization every credential write in this module goes through.
///
/// `support::resolve_secret` trims both lanes (env and stdin), and this
/// write-side normalization is the belt-and-braces half: environment
/// secrets routinely carry a trailing newline into the process (a file
/// mounted by a CI secret store, `read KEY < key.txt`, most `.env`
/// loaders), and any lane that ever skips one of the two trims again
/// would make every signed request 401.
///
/// The failure is self-masking, which is why it must be fixed on the WRITE
/// side: every read path trims (`settings search test`, `apply_bearer`), so
/// the CLI keeps reporting the provider as `configured` while the stored
/// value is unusable. Routing both lanes through one function is the point —
/// they had already drifted, `models add` trimming and `settings search set`
/// not, which is exactly the shape of bug a shared helper prevents.
fn secret_for_storage(raw: &str) -> &str {
    raw.trim()
}

/// Credential bookkeeping identical to the GUI's `apply_model_credential`
/// with `old = None` (a fresh model): an empty key means "no secret"
/// (`mark_missing`), a non-empty key is stored under the model's credential
/// reference in the platform credential store and marked configured. The
/// plaintext key never reaches settings.json (`clear_plaintext_key`).
fn apply_new_model_credential<S: CredentialStore>(
    store: &S,
    mut model: SavedModel,
) -> Result<SavedModel, String> {
    let key = secret_for_storage(&model.api_key).to_owned();
    if key.is_empty() {
        model.mark_missing();
    } else {
        let reference = model.credential_reference();
        store
            .set(&reference, &key)
            .map_err(|error| error.user_message())?;
        model.mark_configured(reference);
    }
    Ok(model)
}

/// Pre-secret degraded-store gate shared by `add` and `search set`: their
/// transaction paths are the CLI self-heal lanes for a syntactically corrupt
/// settings.json (the first call moves it aside, a retry succeeds), so this
/// deliberately lets the persisting loader perform that quarantine BEFORE a
/// pasted/env secret is consumed — unlike `edit`, whose read-only pre-check
/// refuses without displacing the file. A degraded store still reports the
/// family's diagnosis and never consumes a secret or touches the keyring.
fn preflight_settings_before_secret_resolution(context: &str) -> Result<(), CliError> {
    if UserPrefs::load_for_validation().is_some() {
        return Ok(());
    }
    // Trigger the existing quarantine recovery on a syntax-corrupt file; a
    // downgrade/permission error stays untouched and still returns degraded.
    let _ = UserPrefs::load_with_read_provenance();
    let remedy = if pinvou3_lib::platform::paths::settings_path().exists() {
        "fix or remove settings.json, then retry"
    } else {
        "the corrupt settings.json was already moved to a quarantine copy, so retrying now starts from fresh settings"
    };
    Err(CliError::failed(format!(
        "settings read degraded: the existing settings file could not be read or parsed; refusing {context} before any secret resolution ({remedy})"
    )))
}

fn add<S: CredentialStore>(
    store: &S,
    spec: AddModel,
    output: OutputMode,
) -> Result<CliOutcome, CliError> {
    let AddModel {
        preset,
        name,
        model,
        base_url,
        api_key_env,
        api_key_stdin,
        context_window,
        max_output,
        reasoning_effort,
        metadata,
        set_active,
    } = spec;
    if name.is_empty() || model.is_empty() || base_url.is_empty() {
        return Err(CliError::usage(
            "--name, --model and --base-url must not be empty",
        ));
    }
    preflight_settings_before_secret_resolution("the add")?;
    // Resolved before any prefs mutation so a missing environment variable is
    // reported without side effects.
    let secret = resolve_secret(&api_key_env, api_key_stdin)?;
    let stores_secret = secret.is_some();
    // The EXACT string the keyring write stores (the trimmed secret), kept
    // for the commit-failure rollback: the shared restore's peer guard
    // compares the backend against what THIS call wrote, so it must be the
    // stored bytes. The snapshot is taken before the transaction owns
    // `saved` (the api_key is fixed at setup — only the id mutates inside
    // the conversion branch); `resolve_secret` already trims and
    // `apply_new_model_credential` trims again through `secret_for_storage`,
    // so the two agree byte for byte.
    let written_secret = secret
        .as_deref()
        .map(secret_for_storage)
        .unwrap_or_default()
        .to_owned();
    let id = new_model_id();
    let saved = SavedModel {
        id: id.clone(),
        name: name.to_owned(),
        alias: metadata.alias,
        preset,
        context_window_tokens: context_window,
        max_output_tokens: max_output,
        reasoning_effort,
        model: model.to_owned(),
        base_url: base_url.to_owned(),
        provider_kind: metadata.provider_kind,
        vendor: metadata.vendor,
        endpoint_mode: metadata.endpoint_mode,
        // CLI-created entries use the default auth posture; keyless
        // declarations (`auth_mode = "none"`) are a settings-page concept.
        auth_mode: None,
        image_capability_override: Default::default(),
        vision_model_id: metadata.vision_model_id,
        api_key: secret.unwrap_or_default(),
        credential_ref: None,
        credential_state: CredentialState::Missing,
        has_secret: false,
        credential_action: None,
        first_run_synthesized: false,
    };
    // Captured before the move into the transaction closure (review P2):
    // the rollback must address the credential that was actually written,
    // and the deterministic reference is a pure function of the saved
    // record's id — the conversion branch REPOINTS this cell when it
    // retains the stock id, because the reference the write creates then
    // differs from the fresh id's (round-36 review J P2, round five).
    let rollback_reference = std::cell::RefCell::new(saved.credential_reference());
    // Whether the keyring write actually happened inside the closure: a
    // failure BEFORE it (the vision-model gate below) must not delete a
    // reference nothing was stored under — a never-written reference errors
    // on most keyrings, and the module's other rollback lanes gate on
    // "written" for exactly that reason.
    let credential_written = std::sync::atomic::AtomicBool::new(false);
    // Restore record armed right before the keyring write: captures the
    // previous value at the (possibly stock-converted) rollback reference
    // authoritatively so a failed commit restores it instead of deleting an
    // uncaptured pre-existing secret. `Unreachable` keeps the fresh-add
    // first-key carve-out (a CLI add has no stored pointer verified).
    let credential_restore = std::cell::RefCell::new(None::<CredentialRestore>);
    // The upsert may reconcile the fresh id onto an existing record with the
    // same canonical identity (review P2); callers must print/activate the
    // id that actually persisted, captured from inside the transaction.
    let retained_id = std::cell::RefCell::new(id.clone());
    // Round-36 review (zhuowp P2, round four): whether the retired stock row
    // was the active model — active carries forward to the converted id.
    let retired_stock_was_active = std::cell::Cell::new(false);
    // Round-36 review (J P2 + zhuowp P2, round six): the failed-Add keyring
    // cleanup runs in the transaction's in-lock RECOVERY hook, not after
    // `update_transaction` returned its error. The plain transaction drops
    // both prefs guards before the caller can react, so a concurrent writer
    // could convert the same still-persisted stock row and commit a fresh
    // credential for the same deterministic reference between this save's
    // failure and its cleanup — the stale delete would then destroy the
    // other writer's committed secret while it reports success. Under the
    // lock the two saves are totally ordered; recovery errors are appended
    // to the save error instead of being swallowed.
    let transaction = UserPrefs::update_transaction_with_recovery(
        |prefs| {
            let mut saved = saved;
            require_known_vision_model(prefs, saved.vision_model_id.as_deref())?;
            // Occupied-identity collision (review P2): an Add onto an identity
            // a saved record already owns must NOT replace or deconfigure it.
            // Resolve the identity BEFORE any credential processing; BOTH
            // shapes are refusals (round-6 review: the older "inherit the
            // retained record's KeepExisting posture" prose below described
            // the removed keyless idempotent contract — both hit-shapes now
            // refuse, and the check the next block implements is the only
            // behavior).
            // Normalize the candidate FIRST (review P2 round 5): provider URL
            // migrations (the minimax legacy origin) happen inside upsert, so an
            // un-normalized candidate misses an existing record stored under the
            // migrated URL — the GUI path already normalizes before resolving.
            prefs.normalize_model_record(&mut saved);
            // Occupied-identity collision (review P2): an Add to an identity a
            // user did not select for editing must NOT replace that record.
            // Resolve BEFORE any credential effect. BOTH shapes are refusals
            // (the follow-up that removed the keyless idempotent no-op — its
            // exit-0 silently discarded --name and every limit; activating the
            // existing record is `models use <id>`). An add with an explicit
            // key is a conflict surfaced BEFORE any credential effect —
            // silently reporting success with the key unused would leave the
            // user believing they (re)configured a credential that was never
            // stored.
            if let Some(hit) = prefs.resolve_model_identity(
                &saved.model,
                saved.preset,
                &saved.base_url,
                Some(&saved.effective_route()),
            ) {
                // Round-36 review (zhuowp P2-3): a fresh install synthesizes the
                // stock first-run row (id "default", keyless). An add resolving
                // onto it REPLACES that row — proceed as a fresh add (the
                // requested name/limits/credential land on the fresh id; active
                // migrates per set_active) instead of idempotent-reporting the
                // stock id or conflicting on an identity the user never chose.
                let stock_was_active =
                    prefs.advanced.active_model_id.as_deref() == Some(hit.as_str());
                if prefs.remove_synthesized_default_row(&hit) {
                    // Round-36 review (zhuowp P2, round four): the replacement
                    // CONVERTS the stock row — keep its id so conversations bound
                    // to the stock id and vision references to it stay valid, and
                    // active carries forward instead of silently falling to an
                    // unrelated earlier model.
                    saved.id = hit.clone();
                    // Round-36 review (J P2, round five): the credential
                    // reference derives from the record's id, and the conversion
                    // just changed it — repoint the rollback at the reference
                    // the write below will actually create, or a failed prefs
                    // commit deletes the never-written fresh-id reference and
                    // leaves the converted id's entry orphaned on the keyring.
                    rollback_reference
                        .borrow_mut()
                        .clone_from(&saved.credential_reference());
                    retired_stock_was_active.set(stock_was_active);
                    // Round-36 review (J P2 + zhuowp P2, round eight): the
                    // conversion RETAINS a stock id that can exact-match a
                    // SURVIVING record's identity (synthesized Local
                    // `qwen36_35b_256k` vs a custom Chat `QWEN36_35B_256K`
                    // at the same endpoint — unequal spellings never
                    // conflicted). Check the FINAL destination against all
                    // surviving rows BEFORE the credential write, so a
                    // refused conversion is a total no-op instead of a
                    // reported failure that leaves the keyring write behind
                    // (the in-lock recovery now also covers any later
                    // mutation error, but the early check keeps the common
                    // case side-effect-free).
                    if prefs.identity_occupied(&saved.id, &saved) {
                        return Err(
                            "another model already exists at the converted stock identity after \
                             normalization; pick a distinct endpoint or model name"
                                .to_string(),
                        );
                    }
                    // Round-36 review (zhuowp P2, round eight): the retained
                    // stock id can turn the selected vision fallback into a
                    // SELF-reference (fallback == the main model). Normalize
                    // it here so persisted state, the reopened form and the
                    // assistant routing agree.
                    if saved.vision_model_id.as_deref() == Some(saved.id.as_str()) {
                        saved.vision_model_id = None;
                    }
                } else {
                    // Review (follow-up): a keyless Add onto an occupied
                    // identity used to exit 0 while persisting NOTHING —
                    // `--name`, the limits and every other flag were
                    // silently discarded. An occupied identity is a
                    // refusal in both shapes; the caller must edit the
                    // record that already owns it.
                    return Err(format!(
                        "a model with the same name and endpoint already exists (id {hit}); edit that record to change its configuration or replace its credential"
                    ));
                }
            }
            let rollback_reference_now = rollback_reference.borrow().clone();
            let previous = if stores_secret {
                match capture_previous_credential(store, &rollback_reference_now) {
                    PreviousCredential::Present(value) => Some(value),
                    PreviousCredential::Absent | PreviousCredential::Unreachable => None,
                    PreviousCredential::ReadFailed(message) => {
                        return Err(format!("credential store unavailable: {message}"));
                    }
                }
            } else {
                None
            };
            let stored = apply_new_model_credential(store, saved.clone())
                .map_err(|error| format!("credential store unavailable: {error}"))?;
            if stores_secret {
                *credential_restore.borrow_mut() = Some(CredentialRestore::for_write(
                    rollback_reference_now,
                    previous,
                    written_secret.clone(),
                ));
            }
            credential_written.store(true, std::sync::atomic::Ordering::Release);
            let persisted = prefs.upsert_model(stored)?;
            if retired_stock_was_active.get() {
                prefs.advanced.active_model_id = Some(persisted.clone());
            }
            retained_id.borrow_mut().clone_from(&persisted);
            if set_active {
                prefs.advanced.active_model_id = Some(persisted);
            }
            Ok(())
        },
        || (),
        || {
            // In-lock rollback (runs while BOTH prefs guards are still held):
            // the closure may have stored the keyring secret before the save
            // failed — undo that write so no orphaned entry outlives the
            // model. `rollback_reference` names the reference the write
            // actually created (the conversion branch repoints it at the
            // retained stock id), covering both the fresh and the collision
            // paths.
            //
            // The undo runs through the shared peer-guarded restore
            // (consolidated from the former local rollback helper): a
            // concurrent writer that committed ITS OWN secret for the same
            // reference inside the window must keep it, and the captured
            // previous value (taken authoritatively before the write) is
            // restored when the failed save overwrote one — on the stock
            // conversion path the rollback reference is the RETAINED stock
            // id, a reference another process can legitimately own. The
            // guard compares the BACKEND against the value THIS call wrote
            // (`written_secret`), so a reference that moved is left alone.
            // Residual (the same unclosable sub-window the shared restore's
            // doc discloses): a NON-flock writer can still commit between
            // the guard read and the restoring set/delete — the settings
            // flock serializes only app writers.
            if stores_secret && credential_written.load(std::sync::atomic::Ordering::Acquire) {
                let reference = rollback_reference.borrow().clone();
                let restore = credential_restore.borrow_mut().take().unwrap_or_else(|| {
                    // Defensive fallback: the write happened without a
                    // captured restore record (should be unreachable).
                    CredentialRestore::Absent {
                        reference,
                        written: written_secret.clone(),
                    }
                });
                restore_credential_after_failed_commit(store, &restore)
                    .map_err(shared_restore_failure_message)
            } else {
                Ok(())
            }
        },
    );
    if let Err(error) = transaction {
        return Err(prefs_error(error));
    }
    let final_id = retained_id.into_inner();
    let text = render(
        output,
        format!("id: {final_id}"),
        &serde_json::json!({ "id": final_id }),
    );
    Ok(success(text))
}

/// `vision_model_id` points at ANOTHER `SavedModel`'s id and its endpoint and
/// credential are reused from there (`prefs::SavedModel::vision_model_id`).
/// A dangling id is not a stored preference, it is a vision fallback that
/// silently never fires, so the reference is resolved against the same
/// in-transaction prefs snapshot the write lands in.
fn require_known_vision_model(
    prefs: &UserPrefs,
    vision_model_id: Option<&str>,
) -> Result<(), String> {
    match vision_model_id {
        Some(target) if prefs.model_by_id(target).is_none() => {
            Err(format!("vision model not found: {target}"))
        }
        _ => Ok(()),
    }
}

/// Applies a [`ModelEdit`] patch onto the stored model. Only the fields whose
/// flag was given are touched; the id is never among them, which is the whole
/// reason `models edit` exists (a remove+add mints a NEW id and orphans every
/// per-session model binding and scheduled-task model pin that referenced the
/// old one).
fn apply_model_edit(model: &mut SavedModel, changes: &ModelEdit) {
    if let Some(preset) = changes.preset {
        model.preset = preset;
    }
    if let Some(name) = &changes.name {
        model.name = name.clone();
    }
    if let Some(wire_model) = &changes.model {
        model.model = wire_model.clone();
    }
    if let Some(base_url) = &changes.base_url {
        model.base_url = base_url.clone();
    }
    if let Some(value) = changes.context_window {
        model.context_window_tokens = value;
    }
    if let Some(value) = changes.max_output {
        model.max_output_tokens = value;
    }
    if let Some(value) = &changes.reasoning_effort {
        model.reasoning_effort = value.clone();
    }
    if let Some(value) = &changes.alias {
        model.alias = value.clone();
    }
    if let Some(value) = &changes.provider_kind {
        model.provider_kind = value.clone();
    }
    if let Some(value) = &changes.vendor {
        model.vendor = value.clone();
    }
    if let Some(value) = &changes.endpoint_mode {
        model.endpoint_mode = value.clone();
    }
    if let Some(value) = &changes.vision_model_id {
        model.vision_model_id = value.clone();
    }
}

/// The CLI's own wording for a failed shared restore — shared with the CLI
/// IMA mirror so every CLI caller surfaces identical clauses per arm.
pub(crate) fn shared_restore_failure_message(failure: CredentialRestoreFailure) -> String {
    match failure {
        CredentialRestoreFailure::PeerCheck(message) => format!(
            "verifying the failed save's credential also failed ({message}); \
             the rollback was skipped and the keyring may still hold the failed save's secret"
        ),
        CredentialRestoreFailure::Restore(message) => {
            format!("restoring the previous credential failed: {message}")
        }
        CredentialRestoreFailure::Delete(message) => {
            format!("removing the failed save's credential failed: {message}")
        }
    }
}

/// The post-commit hook body shared by the three deferred-delete lanes
/// (`models edit --clear-api-key`, `models remove`,
/// `settings search set --clear`): consume the reference the transaction
/// captured and delete its keyring entry, warning — without failing, since
/// the prefs record is already committed and a leftover keyring entry is the
/// benign direction — when the delete errors.
fn delete_after_commit<S: CredentialStore>(
    store: &S,
    reference: Option<CredentialReference>,
    warning: &str,
) {
    if let Some(reference) = reference
        && let Err(error) = store.delete(&reference)
    {
        note!("pinvou: warning: {warning}: {}", error.user_message());
    }
}

/// `models edit <id>`: mutate an existing model IN PLACE. Rotating a key or
/// fixing a `base_url` used to require `remove` + `add`, which mints a new id
/// (`new_model_id`) and therefore orphans per-session model bindings and
/// scheduled-task model pins — the edit that silently breaks other features.
///
/// The credential lanes mirror the GUI's `apply_model_credential` for
/// Replace and Delete; the keyless `KeepExisting` arm intentionally differs
/// (CLI metadata edits take no `--yes`, so they preserve a declared-keyless
/// record's residual credential/pointer instead of deleting it):
/// - no credential flag  -> `KeepExisting`: `credential_ref`,
///   `credential_state` and `has_secret` are carried over untouched. A
///   metadata edit takes no credential option and no `--yes` confirmation,
///   so it never removes a stored credential — a record that DECLARES
///   keyless auth (`auth_mode = "none"`) keeps any residual stored
///   credential here (probes and requests already treat it credential-free;
///   an explicit `--reveal-key` still reads the retained secret on purpose);
///   cleanup stays on the explicit `--clear-api-key --yes` lane or an
///   explicit key replacement, which clears the stale declaration;
/// - `--api-key-env` / `--api-key-stdin` -> `Replace`: `.set()` runs INSIDE
///   the transaction closure, so a save failure never leaves a model marked
///   configured against a secret that was never written;
/// - `--clear-api-key` -> `Delete`: the record is marked missing inside the
///   closure and the keyring `.delete()` is DEFERRED to after the commit
///   (`save_model_inner`/`delete_model_inner`'s ordering contract — deleting
///   first would leave a configured-but-secretless model if the save failed;
///   an orphaned entry is the benign direction). The delete targets only the
///   model's stored `credential_ref`: a never-configured model has no keyring
///   entry, so there is nothing to delete (the same gate `models remove` and
///   `search set --clear` apply).
///   Round-50 review: both the COMMIT-failure and the mutate-error
///   (`upsert_model`) rollbacks run through the shared
///   `restore_credential_after_failed_commit` (with failures formatted by
///   `shared_restore_failure_message`). The two write lanes used to carry
///   line-for-line copies of the module's subtlest invariant, where a
///   one-line divergence would be invisible.
fn edit<S: CredentialStore>(
    store: &S,
    spec: EditModel,
    output: OutputMode,
) -> Result<CliOutcome, CliError> {
    let EditModel {
        id,
        changes,
        api_key_env,
        api_key_stdin,
        clear_api_key,
        yes,
        set_active,
    } = spec;
    // `--clear-api-key` deletes the stored credential (keyring entry and
    // configured bookkeeping), so it opts in explicitly exactly like
    // `models remove` (`require_yes`): destructive actions must not be
    // runnable by a mistyped command.
    if clear_api_key {
        require_yes(yes)?;
    }
    // The id is checked before any secret resolution: `--api-key-stdin`
    // BLOCKS on the pipe, and a mistyped id would consume the pasted key and
    // only then fail — the same pre-check ordering `code providers update`
    // applies to its unknown-id refusal. The read-only probe never
    // quarantines, persists normalization, or touches keyrings. A degraded
    // store refuses HERE, before `resolve_secret` runs: the transaction's
    // own degraded gate would surface the same refusal after the pasted key
    // was consumed, and with `--api-key-env` the missing-variable error
    // would replace the degraded diagnosis entirely (the user chases the
    // wrong problem). Round-11: a corrupt file therefore never consumes a
    // secret for a command that is already doomed.
    match UserPrefs::load_for_validation() {
        Some(prefs) => {
            if prefs.model_by_id(&id).is_none() {
                return Err(CliError::failed(format!("model not found: {id}")));
            }
        }
        None => {
            return Err(CliError::failed(
                "settings read degraded: the existing settings file could not be read or parsed; refusing the edit before any secret resolution (fix or remove settings.json, then retry)"
                    .to_string(),
            ));
        }
    }
    // Resolved before any prefs mutation so a missing environment variable is
    // reported without side effects (same ordering as `add`).
    let secret = resolve_secret(&api_key_env, api_key_stdin)?;
    let replacement = secret.map(|raw| secret_for_storage(&raw).to_owned());
    // The deferred keyring delete travels from the mutate closure (which
    // discovers the reference) to the post-commit hook (which issues it)
    // through a `RefCell`: both closures are `FnOnce` over the same captured
    // environment. Round-49 review: the hook runs via
    // `update_transaction_with_post_commit` right after the save succeeds and
    // BEFORE the settings flock releases, so the delete is totally ordered
    // against a concurrent replacement of the same deterministic reference —
    // the same barrier the GUI's `save_model_inner` applies. A delete that
    // ran after the lock released could destroy a secret that replacement
    // had just committed. `cleared_stored_reference` keeps the "was a stored
    // `credential_ref` removed from settings" bit the `cleared`/`unchanged`
    // receipt below reports (the hook consumes the keyring reference, which
    // stays None for a foreign-service pointer `mark_missing` drops).
    let deferred_delete = std::cell::RefCell::new(Option::<CredentialReference>::None);
    let cleared_stored_reference = std::cell::Cell::new(false);
    // What the closure actually wrote, and what was under that reference
    // before it did. Both are captured INSIDE the transaction rather than
    // read up front: `credential_reference()` prefers the model's stored
    // `credential_ref`, so only the in-transaction snapshot is guaranteed to
    // name the reference the rotation overwrote. A rotation writes over the
    // old secret under that same reference, so deleting on rollback would
    // destroy a secret prefs still points at — a READ ERROR therefore stays
    // distinct from "no previous secret", the same three-way rollback
    // `search_set` documents.
    // What the Replace arm wrote and the verified previous value it
    // overwrote. A failed read refuses the replacement up front (review
    // P2), so the stored previous state is always authoritative: Some =
    // a value that must come back on rollback, None = verified absent,
    // or the first-use carve-out's ASSUMED absence on an unreachable
    // miss for a record with no stored reference (the failed save's key
    // may be deleted outright — the same first-key assumption the add
    // and search lanes document).
    let written = std::cell::RefCell::new(Option::<CredentialRestore>::None);
    let transaction = UserPrefs::update_transaction_with_recovery(
        |prefs| {
            let Some(existing) = prefs.model_by_id(&id) else {
                return Err(format!("model not found: {id}"));
            };
            let mut updated = existing.clone();
            apply_model_edit(&mut updated, &changes);
            // Normalize the candidate BEFORE destination admission (review
            // P2): `apply_model_edit` assigns raw flags, and the migration
            // the matched-id upsert would later perform through
            // `normalize_provider_metadata` (the retired MiniMax origin,
            // coding_plan canonicalization) can move the raw destination
            // ONTO another record's already-occupied identity — the guard
            // below canonicalizes URL spelling but not that migration, so
            // comparing raw values lets the duplicate through. The desktop
            // writer normalizes at the top of its save arm for the same
            // reason; the normalization trio is idempotent, so the later
            // re-normalization inside upsert is a no-op.
            prefs.normalize_model_record(&mut updated);
            // Validate only the reference this edit WRITES: a pre-existing
            // dangling `vision_model_id` (the referenced model was removed —
            // `remove_model` does not cascade) must not fail an unrelated edit,
            // where the GUI's `save_model_inner` (this module's parity anchor)
            // has no such gate. A carried-through reference keeps the GUI's
            // behavior: the dead fallback silently never fires.
            if changes.vision_model_id.is_some() {
                require_known_vision_model(prefs, updated.vision_model_id.as_deref())?;
            }
            // Destination guard (review P2): an identity-changing edit
            // (`--model` / `--base-url` / `--endpoint-mode`) must not land on
            // ANOTHER record's identity — the desktop save arm runs the same
            // locked check before replacing the row, and without it here the
            // matched-id upsert below replaces in place and a duplicate is
            // born while the command reports success. Checked BEFORE any
            // credential effect so a refused edit leaves both the keyring
            // and settings.json untouched.
            if prefs.destination_conflicts(&id, existing, &updated) {
                return Err(
                    "another model already exists at the target identity after normalization; \
                     pick a distinct endpoint or model name"
                        .to_string(),
                );
            }
            match (&replacement, clear_api_key) {
                // Replace: store first, then mark configured, all inside the
                // closure so the save that follows either commits both or neither.
                // The resolver's contract is a returned key is already trimmed
                // and non-empty, so Some is exactly "there is a key to store".
                (Some(key), _) => {
                    // An explicit replacement is the caller deliberately
                    // re-authenticating the endpoint, so a stale keyless
                    // declaration yields — the same explicit-key-outranks-
                    // declaration precedence the probe lanes document, and
                    // the same precedence the GUI's form applies (its payload
                    // builder drops the typed key under a keyless
                    // declaration, so a typed key there means "not
                    // keyless"). The KeepExisting arm below does NOT strip a
                    // residual credential from a declared-keyless record: an
                    // ordinary metadata edit takes no credential option or
                    // `--yes` confirmation, so cleanup stays explicit (the
                    // GUI intercept still prevents a new save from producing
                    // the dual state).
                    if updated.declares_keyless_auth() {
                        updated.auth_mode = None;
                    }
                    let reference = updated
                        .validated_credential_reference()
                        .unwrap_or_else(|| CredentialReference::for_model(&updated.id));
                    // A failed previous-secret read refuses the replacement
                    // BEFORE any keyring effect (review P2): proceeding with
                    // the overwrite would strand the new key over a secret
                    // the rollback cannot revert (its read-error arm leaves
                    // the reference alone by design), and a later failed
                    // commit would leave the committed model's working
                    // credential replaced. Same fail-closed shape as the
                    // desktop Replace arm, and the read is AUTHORITATIVE
                    // (review P2): the process-local VALUE_CACHE survives
                    // other processes' committed writes for the same
                    // reference, so a cached capture would restore a stale
                    // locally observed value over the last committed one on
                    // rollback.
                    let previous = match capture_previous_credential(store, &reference) {
                        PreviousCredential::Present(value) => {
                            if store.os_keyring_unreachable(&reference) {
                                return Err(PREVIOUS_CREDENTIAL_UNVERIFIED_MESSAGE.to_string());
                            }
                            Some(value)
                        }
                        PreviousCredential::Absent => None,
                        PreviousCredential::Unreachable => {
                            // First-use carve-out (review P2, the same decision
                            // the desktop save arm applies): an ambiguous miss
                            // refuses only a REPLACEMENT — a record that still
                            // holds a stored `credential_ref` names a secret in
                            // the keyring this process cannot verify. A record
                            // with no stored reference (the first
                            // `edit --api-key` on a keyless declaration) has
                            // nothing to verify: the write lands in the
                            // writable fallback and the Absent-shape restore
                            // below deletes only what this save writes, so
                            // refusing would make the first credential
                            // impossible to store during a keyring outage the
                            // add and search lanes already ride through.
                            if existing.credential_ref.is_some() {
                                return Err(PREVIOUS_CREDENTIAL_UNVERIFIED_MESSAGE.to_string());
                            }
                            None
                        }
                        PreviousCredential::ReadFailed(message) => return Err(message),
                    };
                    store
                        .set(&reference, key)
                        .map_err(|error| format!("credential store unavailable: {error}"))?;
                    *written.borrow_mut() = Some(CredentialRestore::for_write(
                        reference.clone(),
                        previous,
                        key.clone(),
                    ));
                    updated.mark_configured(reference);
                }
                // Delete: the record is cleared now, the keyring entry in the
                // post-commit hook — gated on the model actually holding a
                // stored `credential_ref`. A never-configured model has no
                // keyring entry, and deleting the `model:{id}` reference
                // `credential_reference()` would synthesize anyway errors on
                // most keyrings — a spurious warning for a no-op. The same gate
                // `models remove` (its `credential_ref` lookup with no fallback)
                // and `search set --clear` (a never-configured provider has no
                // keyring entry) already apply; all three deletion lanes share
                // one contract.
                (_, true) => {
                    // Only a validated model-service pointer is queued for
                    // keyring deletion, but `mark_missing` clears ANY stored
                    // `credential_ref` from settings — so a foreign-service
                    // pointer removed here still earns the `cleared` receipt.
                    cleared_stored_reference.set(updated.credential_ref.is_some());
                    *deferred_delete.borrow_mut() = updated.validated_credential_reference();
                    updated.mark_missing();
                }
                // KeepExisting: the clone already carries the stored credential
                // bookkeeping, so there is nothing to do. In particular an
                // ordinary metadata edit on a declared-keyless record must
                // NOT clear a residual stored credential (round-51 review):
                // it has no credential option and no `--yes` confirmation,
                // the explicit `--clear-api-key --yes` lane owns destructive
                // cleanup, and the read/probe guards already keep a keyless
                // declaration credential-free. The explicit replacement above
                // remains the other cleanup path (it clears the declaration).
                _ => {}
            }
            // The plaintext key never reaches settings.json.
            updated.api_key = String::new();
            // Conflict propagation (review P2): the id always matches here,
            // so this only surfaces if the contract above changes — an
            // occupied-identity conflict must not vanish silently. This is
            // the one mutate error that can fire AFTER the Replace arm
            // already wrote the keyring: roll the write back here, BEFORE
            // the error leaves the critical section — a restore executed
            // after the locks released would race a concurrent writer that
            // committed a newer secret for the same reference (the same
            // delayed-restore witness the GUI lane pins). A restore that
            // ITSELF fails is appended to the save error, never swallowed
            // (review round-5): a silently failed restore leaves the keyring
            // holding the failed save's secret while prefs references the
            // previous one.
            let upsert_result = prefs.upsert_model(updated);
            if let Err(upsert_error) = upsert_result {
                if let Some(restore) = written.borrow_mut().take() {
                    if let Err(restore_error) =
                        restore_credential_after_failed_commit(store, &restore)
                            .map_err(shared_restore_failure_message)
                    {
                        return Err(format!("{upsert_error}; {restore_error}"));
                    }
                }
                return Err(upsert_error);
            }
            if set_active {
                prefs.advanced.active_model_id = Some(id.to_owned());
            }
            Ok(())
        },
        // Runs only after `save_unlocked` succeeded, still under the prefs
        // lock; a failed commit never reaches it, so the secret survives a
        // failed clear (the ordering the unit lane pins).
        || {
            // The explicit `--clear-api-key` removal deletes the keyring
            // entry after the commit; the warning separates removal of the
            // saved reference from successful keyring cleanup, so a leftover
            // entry is not read as a clean delete.
            let warning = format!(
                "model {id} api key cleared from settings, but its keyring \
                 entry could not be deleted"
            );
            delete_after_commit(store, deferred_delete.borrow_mut().take(), &warning);
        },
        // Commit-failure rollback (review P2): runs INSIDE the transaction's
        // critical section — the previous out-of-transaction rollback raced
        // a concurrent writer that could commit a newer secret for the same
        // reference between the failed save and the restore, and the stale
        // restore would silently undo it. Like the mutate-error rollback
        // above, this hook PROPAGATES restore failures by appending them to
        // the transaction error — a restore that cannot run leaves the
        // retained record pointing at a reference that now holds the failed
        // save's key, and the user must be told instead of reading a clean
        // success shape.
        // The peer guard in `restore_credential_after_failed_commit` only
        // undoes OUR write — a reference that no longer holds what this
        // transaction stored was moved by a concurrent writer and must stay
        // untouched.
        || {
            let Some(restore) = written.borrow_mut().take() else {
                return Ok(());
            };
            // The shared restore owns the peer guard (the BACKEND read
            // compared against the value THIS call wrote) and the
            // verified-absence delete — the same rules the GUI runs. The
            // wording stays the CLI's own: a restore that cannot run must
            // name itself in the save error.
            restore_credential_after_failed_commit(store, &restore)
                .map_err(shared_restore_failure_message)
        },
    );
    if let Err(error) = transaction {
        return Err(prefs_error(error));
    }
    let had_stored_reference = cleared_stored_reference.get();
    let credential = if replacement.is_some() {
        "replaced"
    } else if clear_api_key {
        // Round-42 review: mirror `settings search set --clear`'s doctrine —
        // a model with no stored credential reference has nothing to clear,
        // and reporting "cleared" was a success-shaped no-op. `cleared` now
        // means the stored reference was actually removed from settings; the
        // post-commit keyring delete can still fail with its own stderr
        // warning (leaving an orphaned entry), so the receipt does not claim
        // successful keyring cleanup.
        if had_stored_reference {
            "cleared"
        } else {
            "unchanged"
        }
    } else {
        "unchanged"
    };
    let text = render(
        output,
        format!("id: {id}\nupdated: true\ncredential: {credential}"),
        &serde_json::json!({ "id": id, "updated": true, "credential": credential }),
    );
    Ok(success(text))
}

/// Classifies transaction failures: the min-1 rule is an argument-level
/// problem (exit 2); everything else — I/O, credential store, and unknown
/// ids — is a host failure (exit 1). `remove` rejects the min-1 rule
/// structurally before the transaction, so the prefix match here is only a
/// backstop (e.g. a concurrent removal shrinking the list mid-run). Unknown
/// ids exit 1 like every other family (`sessions`, `knowledge`,
/// `scheduled`): a lookup miss against the live store is a runtime failure,
/// not argv misuse, and scripts branch on the same code across families.
/// Messages are already redacted by the credential layer.
fn prefs_error(error: String) -> CliError {
    if error.starts_with("cannot remove the last") {
        CliError::usage(error)
    } else {
        CliError::failed(error)
    }
}

/// The GUI's min-1-model rule message, shared by the up-front usage check in
/// `remove` and the in-transaction backstop so the wording cannot drift.
const REMOVE_LAST_MODEL_MESSAGE: &str =
    "cannot remove the last remaining model; add another model first";

fn remove<S: CredentialStore>(
    store: &S,
    id: &str,
    yes: bool,
    output: OutputMode,
) -> Result<CliOutcome, CliError> {
    require_yes(yes)?;
    // Structural min-1 classification: probe the prefs read-only and reject
    // up front, so the usage exit code does not depend on string-matching the
    // transaction error below (which stays as a backstop). The probe never
    // quarantines/persists/touches keyrings; a degraded store returns None
    // and defers to the transaction, which owns the quarantine and the
    // documented exit-1 degraded refusal.
    if let Some(prefs) = UserPrefs::load_for_validation()
        && prefs.model_by_id(id).is_some()
        && prefs.advanced.saved_models.len() <= 1
    {
        return Err(CliError::usage(REMOVE_LAST_MODEL_MESSAGE));
    }
    // The keyring delete runs in the post-commit hook, still inside the
    // settings-flock critical section (`update_transaction_with_post_commit`):
    // deleting first left a save failure with a model that is still
    // configured but secretless, and deleting after the lock released would
    // let a concurrent replacement of the same deterministic reference commit
    // a fresh secret that the stale delete then destroys — the peer-clobber
    // window the GUI's `delete_model_inner` already closed. A secret left
    // behind by a failed delete is the benign direction: the prefs record no
    // longer references it. The reference travels from the mutate closure to
    // the hook through a `RefCell` because both closures are `FnOnce` over
    // the same captured environment.
    let deferred_delete = std::cell::RefCell::new(Option::<CredentialReference>::None);
    UserPrefs::update_transaction_with_post_commit(
        |prefs| {
            if prefs.model_by_id(id).is_none() {
                return Err(format!("model not found: {id}"));
            }
            if prefs.advanced.saved_models.len() <= 1 {
                return Err(REMOVE_LAST_MODEL_MESSAGE.to_owned());
            }
            if let Some(reference) = prefs
                .model_by_id(id)
                .and_then(|model| model.validated_credential_reference())
            {
                *deferred_delete.borrow_mut() = Some(reference);
            }
            prefs.remove_model(id);
            Ok(())
        },
        || {
            delete_after_commit(
                store,
                deferred_delete.borrow_mut().take(),
                &format!("model {id} removed, but its keyring secret could not be deleted"),
            );
        },
    )
    .map_err(prefs_error)?;
    let text = render(
        output,
        format!("removed: {id}"),
        &serde_json::json!({ "removed": id }),
    );
    Ok(success(text))
}

fn use_model(id: &str, output: OutputMode) -> Result<CliOutcome, CliError> {
    UserPrefs::update_transaction(|prefs| {
        if prefs.model_by_id(id).is_none() {
            return Err(format!("model not found: {id}"));
        }
        prefs.advanced.active_model_id = Some(id.to_owned());
        Ok(())
    })
    .map_err(prefs_error)?;
    let text = render(
        output,
        format!("active: {id}"),
        &serde_json::json!({ "active": id }),
    );
    Ok(success(text))
}

fn find_model(prefs: &UserPrefs, id: &str) -> Result<SavedModel, CliError> {
    prefs
        .model_by_id(id)
        .cloned()
        // Unknown ids exit 1 like every other family — see `prefs_error`.
        .ok_or_else(|| CliError::failed(format!("model not found: {id}")))
}

/// Resolves a stored credential exactly like the GUI's
/// `resolve_saved_model_key`: read the validated model-service reference out
/// of the saved model and fetch it from the credential store. A model without
/// `credential_ref` — or with a foreign-service `credential_ref` that
/// `validated_credential_reference` rejects — has no model secret to follow
/// and resolves `Ok(None)` without reading that reference.
///
/// Round-48 review: under the file-fallback valves, a `get` miss cannot
/// distinguish "never stored" from "stored in the OS keyring this process
/// cannot reach" — the `CredentialStore` trait doc prescribes that
/// secret-classification callers consult [`CredentialStore::os_keyring_unreachable`]
/// for exactly this. Returns `Err("credential_unavailable: …")` when the
/// miss is actually an unreachable-keyring situation, so a caller can avoid
/// reporting a false `credential_state: missing` / `api_key: null` a script
/// might act on (e.g. conclude the key is gone and overwrite it).
fn resolve_saved_model_key_honest<S: CredentialStore>(
    store: &S,
    model: &SavedModel,
) -> Result<Option<String>, String> {
    let Some(reference) = model.validated_credential_reference() else {
        return Ok(None);
    };
    let resolved = store
        .get(&reference)
        .map_err(|error| error.user_message())?;
    honest_reference_get(store, &reference, resolved, || {
        format!(
            "the OS keyring holding {} is unreachable from this process; the stored key cannot be revealed or verified here",
            reference.account
        )
    })
}

/// The honest-miss rule [`resolve_saved_model_key_honest`] owns and the
/// search lane shares (round-50 review): under the file-fallback valves a
/// `get` miss cannot distinguish "never stored" from "stored in an OS
/// keyring this process cannot reach", so a miss on a reference the keyring
/// holds but cannot serve must ERROR with the lane's own wording instead of
/// answering a false `None` a script might act on. `value` is the lane's
/// already-fetched (and, on the search lane, trimmed) `get` result — the
/// rule fires only on a miss, and each lane supplies its exact
/// unreachable-keyring message (the model key can still be revealed from a
/// process that reaches the keyring; the search key only verified).
fn honest_reference_get<S: CredentialStore>(
    store: &S,
    reference: &CredentialReference,
    value: Option<String>,
    unreachable_message: impl FnOnce() -> String,
) -> Result<Option<String>, String> {
    if value.is_none() && store.os_keyring_unreachable(reference) {
        return Err(unreachable_message());
    }
    Ok(value)
}

/// The one `credential_unavailable` mapping every honest-resolver caller in
/// this module applies: an unreachable OS keyring is a host failure (exit 1)
/// naming the credential, never a silent "no stored key" the caller would
/// then misreport or the endpoint would 401 into a misleading
/// classification.
fn resolve_honest_saved_key<S: CredentialStore>(
    store: &S,
    model: &SavedModel,
) -> Result<Option<String>, CliError> {
    resolve_saved_model_key_honest(store, model)
        .map_err(|error| CliError::failed(format!("credential_unavailable: {error}")))
}

fn show<S: CredentialStore>(
    store: &S,
    id: &str,
    reveal_key: bool,
    output: OutputMode,
) -> Result<CliOutcome, CliError> {
    let prefs = safe_prefs(store);
    let model = find_model(&prefs, id)?;
    let active_id = prefs.active_model().map(|active| active.id.as_str());
    // The only path where a secret value is ever printed; --reveal-key mirrors
    // the GUI "reveal key" action (environment-overridden credentials are not
    // echoed, matching reveal_model_api_key).
    let revealed = if reveal_key {
        if model.credential_state == CredentialState::EnvOverride {
            None
        } else {
            // Round-48: the honest resolver refuses to answer `None`
            // when the OS keyring is merely unreachable — a false
            // "not stored" here is three false statements in one block
            // (`credential_state: missing`, `api_key: null`,
            // `api_key_source: none`).
            Some(resolve_honest_saved_key(store, &model)?)
        }
    } else {
        None
    };
    // Where the key the model actually signs with comes from. `(not stored)`
    // used to be printed for an `EnvOverride` model too, which is simply
    // false: that model HAS a key, supplied by the environment — the CLI just
    // refuses to echo a value it does not own (mirroring
    // `reveal_model_api_key`). Naming the source keeps the three outcomes
    // distinguishable in both renderings instead of collapsing them to one
    // `null` / one `(not stored)`.
    let key_source = if model.credential_state == CredentialState::EnvOverride {
        "environment"
    } else if revealed.as_ref().is_some_and(|inner| inner.is_some()) {
        "credential_store"
    } else {
        "none"
    };
    let mut json = model_entry_json(&model, active_id);
    if reveal_key {
        json["api_key"] = serde_json::json!(revealed.clone().flatten());
        json["api_key_source"] = serde_json::json!(key_source);
    }
    // Every untrusted cell is collapsed for the same reason as the `models
    // list` rows: a name carrying `\n` would forge extra `key: value` lines
    // in this block.
    let mut human = format!(
        "id: {}\nname: {}\npreset: {}\nmodel: {}\nbase_url: {}\ncontext_window: {}\nmax_output: {}\nreasoning_effort: {}\nactive: {}\ncredential_state: {}\nhas_secret: {}",
        collapse_control_characters(&model.id),
        collapse_control_characters(&model.name),
        model.preset.as_str(),
        collapse_control_characters(&model.model),
        collapse_control_characters(&model.base_url),
        optional_u32(model.context_window_tokens),
        optional_u32(model.max_output_tokens),
        collapse_control_characters(model.reasoning_effort.as_deref().unwrap_or("default")),
        active_id == Some(model.id.as_str()),
        credential_state_str(model.credential_state),
        model.has_secret,
    );
    // Round-40 review: the five writable metadata fields `model_entry_json`
    // carries and `models add`/`edit` accept (`vendor` drives
    // reasoning-protocol routing) were absent from the human block, so a
    // `models edit --vendor glm` gave the user no way to confirm the write
    // without `--output json` — against the same-facts claim. Rendered
    // only when set, after the fixed fields and before the reveal block,
    // so `api_key_source`/`api_key` stay the last lines.
    for (field, value) in [
        ("alias", model.alias.as_deref()),
        ("provider_kind", model.provider_kind.as_deref()),
        ("vendor", model.vendor.as_deref()),
        ("endpoint_mode", model.endpoint_mode.as_deref()),
        ("auth_mode", model.auth_mode.as_deref()),
        ("vision_model_id", model.vision_model_id.as_deref()),
    ] {
        if let Some(value) = value {
            human.push_str(&format!(
                "\n{field}: {}",
                collapse_control_characters(value)
            ));
        }
    }
    if reveal_key {
        let value = match revealed.flatten() {
            Some(key) => key,
            // Not collapsed: this is a literal placeholder, not stored data.
            // The variable name comes from the same const the env-override
            // check reads (`refresh_credential_states_with_store`), so the
            // wording cannot drift from what actually classifies the model.
            None if key_source == "environment" => format!(
                "(supplied by the {MODEL_API_KEY_ENV_OVERRIDE} environment override; not echoed)"
            ),
            None => "(not stored)".to_owned(),
        };
        // `api_key_source` goes FIRST so the revealed secret — the one cell
        // that must be rendered verbatim and therefore cannot be collapsed —
        // stays the last line and cannot forge a field after itself.
        human.push_str(&format!("\napi_key_source: {key_source}\napi_key: {value}"));
    }
    Ok(success(render(output, human, &json)))
}

fn credential_state_str(state: CredentialState) -> &'static str {
    match state {
        CredentialState::Missing => "missing",
        CredentialState::Configured => "configured",
        CredentialState::EnvOverride => "env_override",
        CredentialState::Unavailable => "unavailable",
    }
}

// ---------------------------------------------------------------------------
// Connection probes (network). Mirrors app/commands/settings.rs +
// core/model_endpoint.rs; not covered by default tests.
// ---------------------------------------------------------------------------

/// `GET {base}/models` result classification, mirroring
/// `ModelConnectionTestResult` with the GUI's stable snake_case codes.
struct ConnectionProbe {
    ok: bool,
    code: &'static str,
    detail: Option<String>,
    http_status: Option<u16>,
}

fn connection_http_result(status: reqwest::StatusCode) -> ConnectionProbe {
    // The status ladder is the app's shared one (`model_probe`
    // facade): both surfaces classify from the same table.
    let code = pinvou3_lib::model_probe::model_probe_http_code(status);
    ConnectionProbe {
        ok: status.is_success(),
        code,
        detail: Some(format!("HTTP {}", status.as_u16())),
        http_status: Some(status.as_u16()),
    }
}

fn connection_error_result(error: &reqwest::Error) -> ConnectionProbe {
    // Round-43 review posture, now enforced in one place: reqwest's Display
    // embeds the full URL, userinfo included, and `redact_secret`'s generic
    // heuristic needs a digit — the shared ladder
    // (`model_probe::model_probe_transport_code`) applies the two-pass scrub
    // before the keyword match, so the CLI lane and the GUI lane redact
    // identically by construction.
    let (code, raw) = pinvou3_lib::model_probe::model_probe_transport_code(error);
    ConnectionProbe {
        ok: false,
        code,
        detail: Some(raw),
        http_status: None,
    }
}

/// `models test <id>`: GET `{base_url}/models` with the saved credential
/// (8s timeout; Anthropic official endpoints authenticate with x-api-key +
/// anthropic-version). Request shape and auth split match the GUI "test
/// connection" button exactly; the GUI-only part NOT reproduced is the
/// success-path FACT ENRICHMENT (the GUI attaches the matched entry's
/// context/output facts + fact_model to the result so its form can
/// prefill — round-5 review m1: previously disclosed nowhere while the
/// wording claimed "exactly").
fn test_connection<S: CredentialStore>(
    store: &S,
    id: &str,
    output: OutputMode,
) -> Result<CliOutcome, CliError> {
    let prefs = plain_prefs();
    let model = find_model(&prefs, id)?;
    // A keychain failure is a probe RESULT, not a crash: like every other
    // `models test` outcome it renders a single-line JSON row on stdout
    // (with `credential_unavailable`), so scripts can branch on it instead
    // of parsing stderr text. Parity by design: the GUI's connection test
    // resolves the stored key identically, so env-overridden keys (the
    // `MODEL_API_KEY_ENV_OVERRIDE` variable) are not honored here either.
    // Round-49 review: the resolution is the HONEST variant — under the
    // file-fallback valves a plain miss cannot distinguish "never stored"
    // from "stored in the OS keyring this process cannot reach", and the
    // latter must surface as `credential_unavailable`, not masquerade as an
    // unauthenticated probe that the endpoint then 401s into `auth_invalid`
    // (the same mapping `show --reveal-key` applies).
    // Keyless parity (GUI probe ladder): a record that itself declares the
    // endpoint keyless must probe credential-free even with a residual
    // stored credential (hand-edited settings.json can carry both) — the
    // CLI's test must exercise the posture the engine will reproduce.
    let key = if model.declares_keyless_auth() {
        String::new()
    } else {
        match resolve_saved_model_key_honest(store, &model) {
            Ok(key) => key.unwrap_or_default(),
            Err(error) => {
                let probe = ConnectionProbe {
                    ok: false,
                    code: "credential_unavailable",
                    detail: Some(error.to_string()),
                    http_status: None,
                };
                return Ok(render_probe_outcome(&probe, output));
            }
        }
    };
    let probe = run_connection_probe(&model.base_url, &key);
    Ok(render_probe_outcome(&probe, output))
}

fn render_probe_outcome(probe: &ConnectionProbe, output: OutputMode) -> CliOutcome {
    let json = serde_json::json!({
        "ok": probe.ok,
        "code": probe.code,
        "detail": probe.detail,
        "http_status": probe.http_status,
    });
    let mut human = format!("ok: {}\ncode: {}", probe.ok, probe.code);
    if let Some(detail) = &probe.detail {
        human.push_str(&format!("\ndetail: {detail}"));
    }
    // A completed probe reports its result; the exit code reflects whether
    // the endpoint accepted the request (scripts branch on it).
    CliOutcome {
        exit_code: if probe.ok {
            ExitCode::Success
        } else {
            ExitCode::Failed
        },
        stdout: render(output, human, &json),
    }
}

fn run_connection_probe(base_url: &str, key: &str) -> ConnectionProbe {
    let parsed_url =
        match reqwest::Url::parse(&pinvou3_lib::model_probe::models_probe_url(base_url)) {
            Ok(url) => url,
            Err(error) => {
                return ConnectionProbe {
                    ok: false,
                    code: "invalid_url",
                    detail: Some(error.to_string()),
                    http_status: None,
                };
            }
        };
    let Some(client) = connection_client() else {
        return ConnectionProbe {
            ok: false,
            code: "client_error",
            detail: None,
            http_status: None,
        };
    };
    match connection_probe_request(client, &parsed_url, base_url, key).send() {
        Ok(response) => connection_http_result(response.status()),
        Err(error) => connection_error_result(&error),
    }
}

/// The `models test` request, factored out of [`run_connection_probe`] so the
/// header contract is inspectable without a network (the unit test builds the
/// request and reads its headers; nothing is sent).
///
/// The Go gateway (`/zen/go/v1`) has rejected auxiliary requests without the
/// `x-opencode-session` affinity header with 400 `MissingSessionID` since
/// 2026-09; the GUI probe this lane mirrors attaches it
/// (`with_opencode_session_header(req, base_url, "connection-test")`), so the
/// CLI probe must too — with the SAME conversation key and the same
/// deterministic derivation, so both surfaces send the same value for the
/// same endpoint, not merely a well-formed one. The app helper itself takes
/// the async `reqwest::RequestBuilder`, which the blocking client here
/// cannot consume; the gate + id functions are the shared surface (re-exported
/// through `pinvou3_lib::model_probe`).
fn connection_probe_request(
    client: &'static reqwest::blocking::Client,
    parsed_url: &reqwest::Url,
    base_url: &str,
    key: &str,
) -> reqwest::blocking::RequestBuilder {
    let mut request = client.get(parsed_url.clone());
    if !key.trim().is_empty() {
        request = if pinvou3_lib::model_probe::is_anthropic_api_url(parsed_url) {
            request
                .header("x-api-key", key.trim())
                .header("anthropic-version", DISCOVER_ANTHROPIC_VERSION)
        } else {
            request.bearer_auth(key.trim())
        };
    }
    if pinvou3_lib::model_probe::is_opencode_gateway_base_url(base_url) {
        request = request.header(
            "x-opencode-session",
            pinvou3_lib::model_probe::opencode_session_id_for("connection-test"),
        );
    }
    request
}

// --- local server kind probe (models probe-local) ---

/// Where a URL handed to [`is_loopback_url`] came from, which decides how a
/// malformed one is classified.
///
/// A URL typed on the command line is the caller's mistake: usage, exit 2,
/// and re-running with a corrected argument fixes it. A `base_url` read back
/// out of `settings.json` is not something argv can be blamed for — the
/// invocation was well-formed and the host's own state is broken — so it is a
/// host failure, exit 1. `models test` already classifies exactly this
/// condition that way (`{"code":"invalid_url"}`, exit 1, `run_connection_probe`),
/// and probe-local reporting the same corrupt stored value as a usage error
/// made the two commands disagree about the same fact.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum UrlOrigin {
    /// Supplied by the user as `--url`.
    Argument,
    /// Read out of the persisted model configuration.
    StoredConfig,
}

impl UrlOrigin {
    /// Malformed-URL error carrying this origin's exit-code classification.
    fn malformed(self, detail: impl std::fmt::Display) -> CliError {
        match self {
            Self::Argument => CliError::usage(format!("probe-local url {detail}")),
            Self::StoredConfig => {
                CliError::failed(format!("invalid_url: the active model base_url {detail}"))
            }
        }
    }
}

/// Loopback-only guard for `probe-local`: the CLI refuses non-loopback hosts
/// with a usage error instead of the GUI's silent "generic" fallback, so a
/// typo can never send a probe request to a remote endpoint. `origin` decides
/// only how a MALFORMED url is classified (see [`UrlOrigin`]); a well-formed
/// non-loopback url returns `Ok(false)` for the caller to refuse.
fn is_loopback_url(raw: &str, origin: UrlOrigin) -> Result<bool, CliError> {
    let url = reqwest::Url::parse(raw.trim())
        .map_err(|error| origin.malformed(format!("is not a valid url: {error}")))?;
    let Some(host) = url.host_str() else {
        return Err(origin.malformed("has no host"));
    };
    let host = host.trim_start_matches('[').trim_end_matches(']');
    if host.eq_ignore_ascii_case("localhost") {
        return Ok(true);
    }
    // Parse as an IP instead of string-prefix matching: "127.evil.com"
    // starts with "127." but resolves to a remote host.
    let Ok(address) = host.parse::<std::net::IpAddr>() else {
        return Ok(false);
    };
    Ok(address.is_loopback())
}

/// Strips a trailing `/v1` so native endpoints (`/api/tags`, `/props`, ...)
/// are reached at the API root. The rule lives in the app's
/// `model_probe::strip_v1_suffix` (re-exported through the round-41 facade
/// widening); this wrapper only flattens its `Option<String>` (always
/// `Some` by construction) so the local call sites keep their `String`
/// shape.
fn strip_v1_suffix(url: &str) -> String {
    pinvou3_lib::model_probe::strip_v1_suffix(url).unwrap_or_default()
}

/// One process-wide blocking client per probe lane, mirroring how the GUI
/// reuses its `shared_probe_client`. Every network lane in this module runs
/// through one of these ([`probe_client`], [`connection_client`],
/// [`search_probe_client`]); constructing a `reqwest::blocking::Client` per
/// call — as the sequential mirror did on `models test` and `settings search
/// test` — threw away the connection pool AND spun up a new internal runtime
/// thread for every request. The lanes differ only in timeout (and, for the
/// local-server probes, redirects); a `OnceLock` per lane keeps each client
/// (and its keep-alive pool) for the whole process, so the concurrent
/// candidates in [`probe_candidates`] share one client safely
/// (`reqwest::blocking::Client` is `Send + Sync`).
fn singleton_client(
    cell: &'static std::sync::OnceLock<Option<reqwest::blocking::Client>>,
    configure: impl FnOnce(reqwest::blocking::ClientBuilder) -> reqwest::blocking::ClientBuilder,
) -> Option<&'static reqwest::blocking::Client> {
    cell.get_or_init(|| configure(reqwest::blocking::Client::builder()).build().ok())
        .as_ref()
}

/// The local-server probe client (`models probe-local`), used from inside
/// `get_json` by up to eight concurrent candidate requests.
fn probe_client() -> Option<&'static reqwest::blocking::Client> {
    static CLIENT: std::sync::OnceLock<Option<reqwest::blocking::Client>> =
        std::sync::OnceLock::new();
    singleton_client(&CLIENT, |builder| {
        builder
            .timeout(Duration::from_secs(3))
            // Local model servers have no business redirecting; following
            // a 302 would let a loopback service turn the probe into an
            // arbitrary remote request.
            .redirect(reqwest::redirect::Policy::none())
    })
}

/// The model-connection client (`models test`): 8 s timeout, matching the
/// GUI's connection-test button, and redirects DISABLED — the same policy
/// the GUI's `probe_model_connection` pins (this PR's round-3 review).
/// The lane carries `x-api-key` + `anthropic-version` for anthropic
/// official hosts, and reqwest strips only the Authorization/Cookie family
/// on a cross-origin redirect, so a followed 302 would re-send those
/// custom headers to a host the user never named. With redirects off, a
/// 3xx arrives as the final response and classifies through the shared
/// status ladder ([`connection_http_result`] → `model_probe_http_code`,
/// code `redirect`) — status handling unchanged, one hop fewer.
fn connection_client() -> Option<&'static reqwest::blocking::Client> {
    static CLIENT: std::sync::OnceLock<Option<reqwest::blocking::Client>> =
        std::sync::OnceLock::new();
    singleton_client(&CLIENT, |builder| {
        builder
            .timeout(Duration::from_secs(8))
            .redirect(reqwest::redirect::Policy::none())
    })
}

/// The `models discover` client: the connection client's 8 s timeout PLUS
/// redirects disabled. Discovery sends carry user credentials in custom
/// headers (`x-api-key`, `x-goog-api-key`), and reqwest strips only the
/// Authorization/Cookie family on a cross-origin redirect — following one
/// would re-send those headers to a host the user never named (the reason
/// [`probe_client`] pins `Policy::none()` for the local probes and
/// [`connection_client`] for `models test`; the GUI pins the same policy
/// on both its counterparts). A one-shot listing has no business following
/// a 302 anyway: with redirects off, a 3xx response arrives as-is and
/// classifies as an ordinary `error` row with its status kept
/// ([`discovery_status_listing`]). Deliberate divergence, round-5 review
/// m1 disclosure: the GUI's LOCAL lanes ride its shared probe client,
/// which FOLLOWS redirects on a 3s deadline — this surface is stricter
/// everywhere (no-redirect, 3s kind probes / 8s native listings), so a
/// redirecting loopback shim classifies differently per surface by
/// design (a 302 lists via the follow on the GUI and falls back here).
fn discovery_client() -> Option<&'static reqwest::blocking::Client> {
    static CLIENT: std::sync::OnceLock<Option<reqwest::blocking::Client>> =
        std::sync::OnceLock::new();
    singleton_client(&CLIENT, |builder| {
        builder
            .timeout(Duration::from_secs(8))
            .redirect(reqwest::redirect::Policy::none())
    })
}

/// The `settings search test` client: [`SEARCH_PROBE_TIMEOUT`] (15 s, the
/// product's own search timeout) — the 8 s of `models test` is too tight for
/// these endpoints, and a premature `timeout` on a perfectly good key would
/// be a false negative.
fn search_probe_client() -> Option<&'static reqwest::blocking::Client> {
    static CLIENT: std::sync::OnceLock<Option<reqwest::blocking::Client>> =
        std::sync::OnceLock::new();
    singleton_client(&CLIENT, |builder| builder.timeout(SEARCH_PROBE_TIMEOUT))
}

fn apply_bearer(
    request: reqwest::blocking::RequestBuilder,
    bearer: Option<&str>,
) -> reqwest::blocking::RequestBuilder {
    match bearer.map(str::trim).filter(|key| !key.is_empty()) {
        Some(key) => request.bearer_auth(key),
        None => request,
    }
}

/// Generous cap on one probe/model-list/search response body: the timeout
/// bounds time, but a hostile loopback endpoint can stream within it — the
/// same bounded-IO rule every other CLI read follows.
const PROBE_BODY_CAP_BYTES: usize = 4 * 1024 * 1024;

/// The outcome of one capped body read: the bytes, or WHICH bounded-IO rule
/// failed — the search lane reports a read error (`response_unreadable`)
/// differently from an over-cap body (`response_too_large`), while the JSON
/// reader and the Bing shape check degrade both to "no usable body".
/// `UnreadableTimeout` (round-3 review minor) splits the timeout case out of
/// `Unreadable`: the discovery ladder reports a mid-body STALL as transport
/// `timeout` (the GUI's `BodyReadFail::MidStreamTimeout`), a distinct
/// retry-hint voice from a plain proxy cut (`network`); every other lane
/// folds the two back together.
enum BodyRead {
    Bytes(Vec<u8>),
    Unreadable,
    UnreadableTimeout,
    TooLarge,
}

/// Whether one blocking-read io error carries a reqwest TIMEOUT in its
/// source chain (the blocking `Read` impl wraps the reqwest error as the
/// io error's source). URL-free: only structured flags are read.
fn body_read_is_timeout(error: &std::io::Error) -> bool {
    use std::error::Error as _;
    let mut source = error.source();
    while let Some(err) = source {
        if let Some(reqwest_error) = err.downcast_ref::<reqwest::Error>() {
            return reqwest_error.is_timeout();
        }
        // The blocking reader's client deadline surfaces as an OPAQUE
        // hyper-util timeout: kind Other, not downcast-able to
        // reqwest::Error or io::Error, its Display exactly the canonical
        // std TimedOut phrase. Exact-equality is the only honest signal
        // here (found by the round-5 stall test: the walk above never
        // matched a real mid-body stall, so the timeout split was
        // unreachable in practice and every stall read as a plain
        // network cut) — a substring scan would repeat the URL-bias
        // mistake the TLS arm fixed, exact equality cannot fire on
        // arbitrary embedded text.
        if err.to_string() == "operation timed out" {
            return true;
        }
        source = err.source();
    }
    false
}

/// Reads one probe response body under `cap` — the bounded-IO rule every
/// network read in this module follows: the timeout bounds time, but a
/// hostile endpoint can stream within it. The cap is a parameter because
/// the lanes legitimately differ: probes and search ride
/// [`PROBE_BODY_CAP_BYTES`], while the discovery listing read uses
/// [`DISCOVER_BODY_CAP_BYTES`], mirroring the GUI's listing cap.
fn read_body_capped(response: reqwest::blocking::Response, cap: usize) -> BodyRead {
    let mut bytes = Vec::new();
    if let Err(error) = response.take(cap as u64 + 1).read_to_end(&mut bytes) {
        // Timeout split (round-3 review minor): a mid-body stall is a
        // different retry hint than a proxy cut; see `BodyRead`.
        if body_read_is_timeout(&error) {
            return BodyRead::UnreadableTimeout;
        }
        return BodyRead::Unreadable;
    }
    if bytes.len() > cap {
        return BodyRead::TooLarge;
    }
    BodyRead::Bytes(bytes)
}

/// Reads and parses a probe response body under [`PROBE_BODY_CAP_BYTES`];
/// an over-cap or non-JSON body degrades to `None` like any other probe
/// failure.
fn read_json_capped(response: reqwest::blocking::Response) -> Option<serde_json::Value> {
    match read_body_capped(response, PROBE_BODY_CAP_BYTES) {
        BodyRead::Bytes(bytes) => serde_json::from_slice(&bytes).ok(),
        BodyRead::Unreadable | BodyRead::UnreadableTimeout | BodyRead::TooLarge => None,
    }
}

fn get_json(url: &str, bearer: Option<&str>) -> Option<serde_json::Value> {
    let response = apply_bearer(probe_client()?.get(url), bearer)
        .send()
        .ok()?
        .error_for_status()
        .ok()?;
    read_json_capped(response)
}

/// Shared shape of the Ollama and LM Studio signature probes: `GET
/// {base}{path}` (after the `/v1` strip) must answer with a JSON array under
/// `key` holding at least one entry whose `field` is a non-blank string.
fn probe_non_empty_str_field(
    base_url: &str,
    bearer: Option<&str>,
    path: &str,
    key: &str,
    field: &str,
) -> bool {
    get_json(&format!("{}{path}", strip_v1_suffix(base_url)), bearer).is_some_and(|value| {
        value
            .get(key)
            .and_then(serde_json::Value::as_array)
            .is_some_and(|models| {
                models.iter().any(|item| {
                    item.get(field)
                        .and_then(serde_json::Value::as_str)
                        .is_some_and(|value| !value.trim().is_empty())
                })
            })
    })
}

fn probe_ollama_tags(base_url: &str, bearer: Option<&str>) -> bool {
    probe_non_empty_str_field(base_url, bearer, "/api/tags", "models", "name")
}

fn probe_lmstudio_v0(base_url: &str, bearer: Option<&str>) -> bool {
    probe_non_empty_str_field(base_url, bearer, "/api/v0/models", "data", "id")
}

fn probe_koboldcpp(base_url: &str, bearer: Option<&str>) -> bool {
    get_json(
        &format!("{}/api/extra/version", strip_v1_suffix(base_url)),
        bearer,
    )
    .and_then(|value| {
        value
            .get("result")
            .and_then(serde_json::Value::as_str)
            .map(|result| result.to_ascii_lowercase().contains("koboldcpp"))
    })
    .unwrap_or(false)
}

fn probe_llamacpp(base_url: &str, bearer: Option<&str>) -> bool {
    get_json(&format!("{}/props", strip_v1_suffix(base_url)), bearer)
        .and_then(|value| value.as_object().cloned())
        .is_some_and(|object| {
            object.contains_key("default_generation_settings") && object.contains_key("total_slots")
        })
}

fn probe_sglang(base_url: &str, bearer: Option<&str>) -> bool {
    get_json(
        &format!("{}/get_server_info", strip_v1_suffix(base_url)),
        bearer,
    )
    .and_then(|value| {
        value
            .get("version")
            .and_then(serde_json::Value::as_str)
            .map(|_| true)
    })
    .unwrap_or(false)
}

fn is_docker_model_runner_port(base_url: &str) -> bool {
    reqwest::Url::parse(base_url.trim())
        .ok()
        .and_then(|url| url.port_or_known_default())
        == Some(12434)
}

/// Docker Model Runner management API lives at the host root; documented
/// addresses carry `/engines/v1`, `/engines` or `/v1` suffixes.
fn strip_docker_model_runner_root(url: &str) -> String {
    let trimmed = url.trim_end_matches('/');
    for suffix in ["/engines/v1", "/engines", "/v1"] {
        if let Some(root) = trimmed.strip_suffix(suffix) {
            return root.to_owned();
        }
    }
    trimmed.to_owned()
}

fn probe_docker_model_runner(base_url: &str, bearer: Option<&str>) -> bool {
    if !is_docker_model_runner_port(base_url) {
        return false;
    }
    get_json(
        &format!("{}/models", strip_docker_model_runner_root(base_url)),
        bearer,
    )
    .is_some_and(|value| value.is_array())
}

/// Fetches an OpenAI-compatible model-list response body. URL convention:
/// a configured root already ending in `/v1` appends `/models` directly
/// (same convention as the GUI's `fetch_v1_models`); the bare host form
/// (common for local vLLM) gets `/v1/models` appended first. For non-`/v1`
/// version roots (glm `/api/paas/v4`, Volcengine Ark `/api/v3`, etc. — their
/// model list lives at `{base}/models`, and appending `/v1` would 404),
/// retry `{base}/models` once only when the primary candidate clearly
/// reports "path not found" (404/405); auth failures (401/403) are not
/// helped by switching paths, and timeouts/connection refusals mean the
/// host is unreachable — neither is retried, conservatively falling back
/// to no facts. Mirrors the GUI's `fetch_v1_models` fallback exactly.
fn fetch_v1_models(base_url: &str, bearer: Option<&str>) -> V1ModelsProbe {
    let Some(client) = probe_client() else {
        return V1ModelsProbe::Miss;
    };
    let trimmed = base_url.trim_end_matches('/');
    let (primary, fallback) = if trimmed.ends_with("/v1") {
        (format!("{trimmed}/models"), None)
    } else {
        (
            format!("{trimmed}/v1/models"),
            Some(format!("{trimmed}/models")),
        )
    };
    // The gateway affinity header rides both legs (round-5 review m1: the
    // GUI's fetch_v1_models attaches it and this mirror's doc claimed
    // "exactly" — the header was missing, so a gateway-owned loopback base
    // lost the owned_by evidence and degraded tachyon/vllm/lmdeploy kinds
    // to generic where the GUI classified them).
    let Ok(response) =
        with_discovery_affinity(apply_bearer(client.get(&primary), bearer), base_url).send()
    else {
        return V1ModelsProbe::Miss;
    };
    let response = match (response.status().as_u16(), fallback) {
        (200..=299, _) => response,
        (404 | 405, Some(url)) => {
            let Ok(response) =
                with_discovery_affinity(apply_bearer(client.get(&url), bearer), base_url).send()
            else {
                return V1ModelsProbe::Miss;
            };
            match response.status().as_u16() {
                200..=299 => response,
                401 | 403 => return V1ModelsProbe::AuthRequired,
                _ => return V1ModelsProbe::Miss,
            }
        }
        (401 | 403, _) => return V1ModelsProbe::AuthRequired,
        _ => return V1ModelsProbe::Miss,
    };
    read_json_capped(response).map_or(V1ModelsProbe::Miss, V1ModelsProbe::Body)
}

/// What the OpenAI-compatible model list answered, kept as three cases rather
/// than `Option` because "the endpoint refused to talk to me" is a DIFFERENT
/// fact from "the endpoint had nothing to say", and `probe-local` must not
/// report the first as the second. `/v1/models` is the one endpoint every
/// OpenAI-compatible local server exposes, so its 401/403 is the reliable
/// signal that the host is authenticated and every signature probe was
/// answered with a challenge rather than a signature.
#[derive(Debug, Default, PartialEq, Eq)]
enum V1ModelsProbe {
    /// A parsed JSON body.
    Body(serde_json::Value),
    /// 401/403: the endpoint exists and is authenticated, but this probe was
    /// not allowed to see its signature.
    AuthRequired,
    /// Unreachable, non-JSON, over the body cap, or any other status.
    #[default]
    Miss,
}

impl V1ModelsProbe {
    fn body(&self) -> Option<&serde_json::Value> {
        match self {
            Self::Body(value) => Some(value),
            _ => None,
        }
    }
}

fn v1_models_owned_by_matches(value: &serde_json::Value, expected: &str) -> bool {
    value
        .get("data")
        .and_then(serde_json::Value::as_array)
        .is_some_and(|items| {
            items.iter().any(|item| {
                item.get("owned_by")
                    .and_then(serde_json::Value::as_str)
                    .is_some_and(|owned| owned.eq_ignore_ascii_case(expected))
            })
        })
}

/// The kind reported when every signature probe was answered with an
/// authentication challenge. It is deliberately NOT one of the GUI's kind
/// strings: those all assert something about the server's identity, and this
/// case asserts the opposite — that the probe learned nothing. Reporting
/// `generic` here (what the sequential mirror did) is the silently wrong
/// answer the classification must never give.
const LOCAL_KIND_UNKNOWN_AUTHENTICATED: &str = "unknown_authenticated";

/// The companion absence-of-a-classification: a probe thread PANICKED, so
/// the round is incomplete and `generic` would be an answer the probe never
/// earned (the auth sentinel's doctrine, one fault class over).
const LOCAL_KIND_PROBE_FAILED: &str = "probe_failed";

/// One round of candidate probes, as facts rather than as a decision.
/// Mirrors `core/model_endpoint.rs`'s `ProbeCandidateHits` so the priority
/// rule below can be exercised without a network.
#[derive(Debug, Default, PartialEq, Eq)]
struct ProbeCandidateHits {
    docker_mgmt_shape: bool,
    ollama: bool,
    lmstudio_v0: bool,
    koboldcpp: bool,
    llamacpp: bool,
    sglang: bool,
    v1_models: V1ModelsProbe,
    /// A probe thread panicked: the round did not complete, so a no-hit
    /// decision is not a `generic` classification, it is an incomplete one.
    panicked: bool,
}

/// Joins one probe thread from [`probe_candidates`]'s fan-out: `Ok` yields
/// the candidate's hit; a panicked thread degrades to "no hit" (the
/// candidate type's `Default`) and records the panic, so the round stays
/// best-effort and an all-miss round with a dead probe can still report
/// `probe_failed` instead of `generic`. Only the identical join arms are
/// shared — the spawn topology is untouched.
fn join_probe<T: Default>(handle: std::thread::ScopedJoinHandle<'_, T>, panicked: &mut bool) -> T {
    match handle.join() {
        Ok(hit) => hit,
        Err(_) => {
            *panicked = true;
            T::default()
        }
    }
}

/// Issues all seven candidate probes CONCURRENTLY, the way the GUI issues
/// them with `tokio::join!` (`core/model_endpoint.rs`).
///
/// The sequential mirror ran them one after another, so a hung loopback
/// endpoint cost up to 8 x 3 s ~= 24 s instead of the GUI's ~3 s: every probe
/// shares one client-level 3 s timeout, and run in parallel the whole round
/// is bounded by the slowest single request (plus at most one extra window
/// for `fetch_v1_models`'s 404/405 root fallback). `std::thread::scope`
/// borrows `base_url` and `bearer` directly, so this needs no new dependency
/// and no async runtime.
///
/// Running every candidate always — instead of returning early on the first
/// hit — is exactly what the GUI does and cannot change the selected kind:
/// each candidate probes a DIFFERENT endpoint and its hit is independent of
/// the others. It does mean a matched server still receives the remaining
/// probes, which is the price of the ~8x latency win.
fn probe_candidates(base_url: &str, bearer: Option<&str>) -> ProbeCandidateHits {
    std::thread::scope(|scope| {
        let docker = scope.spawn(|| probe_docker_model_runner(base_url, bearer));
        let ollama = scope.spawn(|| probe_ollama_tags(base_url, bearer));
        let lmstudio = scope.spawn(|| probe_lmstudio_v0(base_url, bearer));
        let koboldcpp = scope.spawn(|| probe_koboldcpp(base_url, bearer));
        let llamacpp = scope.spawn(|| probe_llamacpp(base_url, bearer));
        let sglang = scope.spawn(|| probe_sglang(base_url, bearer));
        let v1_models = scope.spawn(|| fetch_v1_models(base_url, bearer));
        // A panicking probe thread degrades to "no hit" rather than taking
        // the command down: the probes are best-effort facts, and one
        // candidate's failure must not lose the other six. The panic itself
        // is still a fact the decision owes the caller (`panicked`), so an
        // all-miss round with a dead probe reports `probe_failed`, not
        // `generic`.
        let mut panicked = false;
        let docker_mgmt_shape = join_probe(docker, &mut panicked);
        let ollama = join_probe(ollama, &mut panicked);
        let lmstudio_v0 = join_probe(lmstudio, &mut panicked);
        let koboldcpp = join_probe(koboldcpp, &mut panicked);
        let llamacpp = join_probe(llamacpp, &mut panicked);
        let sglang = join_probe(sglang, &mut panicked);
        let v1_models = join_probe(v1_models, &mut panicked);
        ProbeCandidateHits {
            docker_mgmt_shape,
            ollama,
            lmstudio_v0,
            koboldcpp,
            llamacpp,
            sglang,
            v1_models,
            panicked,
        }
    })
}

/// The signature-exclusivity priority of the GUI's `select_local_server_kind`
/// (demoted-Ollama order, GUI #686): DMR port gate > LM Studio > KoboldCpp >
/// llama.cpp > Tachyon > SGLang > LMDeploy > vLLM > Ollama > generic. Pure, so
/// the order is pinned by a test instead of by a live server. Tachyon sits
/// BEFORE SGLang (the GUI's own placement): new Tachyon packages also expose
/// `/get_server_info` with a version field, which satisfies SGLang's loose
/// signature — `owned_by == "tachyon"` is the stronger identity evidence.
///
/// Ollama is deliberately LAST among the specific signatures: `/api/tags` is
/// the weakest signature — wrapped deployments (model-store containers, DMR)
/// expose an Ollama-compatible shim on top of the real engine, and a
/// first-place Ollama branch would shadow every one of them (a sglang/vLLM
/// deployment behind such a shim would be misrouted onto the ollama wire). A
/// genuine Ollama server answers none of the stronger signatures, so the
/// demotion does not change its classification.
fn select_local_server_kind_from_hits(hits: &ProbeCandidateHits) -> &'static str {
    if hits.docker_mgmt_shape {
        return "dockermodelrunner";
    }
    if hits.lmstudio_v0 {
        return "lmstudio";
    }
    if hits.koboldcpp {
        return "koboldcpp";
    }
    if hits.llamacpp {
        return "llamacpp";
    }
    // Tachyon BEFORE SGLang (the GUI's ordering): a Tachyon server's
    // /get_server_info satisfies SGLang's loose signature, so deciding
    // sglang first would mislabel every new Tachyon package. The same
    // shared /v1/models body the lmdeploy/vllm arms read below is fetched
    // once by the candidate round.
    if let Some(v1_models) = hits.v1_models.body()
        && v1_models_owned_by_matches(v1_models, "tachyon")
    {
        return "tachyon";
    }
    if hits.sglang {
        return "sglang";
    }
    if let Some(v1_models) = hits.v1_models.body() {
        if v1_models_owned_by_matches(v1_models, "lmdeploy") {
            return "lmdeploy";
        }
        if v1_models_owned_by_matches(v1_models, "vllm") {
            return "vllm";
        }
    }
    if hits.ollama {
        return "ollama";
    }
    // Only reached when nothing matched. An authenticated endpoint answers
    // every signature probe with a challenge, so `generic` here would be a
    // classification the probe never earned.
    if hits.v1_models == V1ModelsProbe::AuthRequired {
        return LOCAL_KIND_UNKNOWN_AUTHENTICATED;
    }
    // An incomplete round must not read as a classification: with a probe
    // thread dead and no signature matched, `generic` is an answer the
    // probe never earned.
    if hits.panicked {
        return LOCAL_KIND_PROBE_FAILED;
    }
    "generic"
}

/// `models probe-local [--url URL [--model ID]] [--api-key-env VAR]`:
/// identify the local inference server kind. Without `--url` the target is
/// the active model's base_url and its stored credential, mirroring the GUI's
/// credential resolution — except that a keyless-declared record (see
/// `SavedModel::declares_keyless_auth`) probes credential-free on both the
/// `--model` and active-model lanes, like `models test` and the GUI ladder.
/// Refuses non-loopback hosts with a usage error before any request is sent.
///
/// `--model ID` is the CLI's spelling of the GUI command's `model_id`
/// parameter (`probe_local_server_kind(base_url, api_key, model_id)`): it
/// names WHICH saved model's stored key the probe should present to the
/// `--url` endpoint. Without it, `--url` alone probes anonymously, an
/// api-key-protected vLLM answers every signature probe with a 401, and the
/// result used to come back as `{"kind":"generic"}` with exit 0 — a silently
/// wrong answer rather than an error.
///
/// The GUI's implicit fallback is deliberately NOT mirrored: it resolves
/// `model_id: None` to `prefs.active_model()`, and `saved_model_for_probe`'s
/// own comment warns that resolving a credential the caller did not name
/// sends one model's key to an arbitrary endpoint. Naming the model is
/// therefore required, and no credential stays the default.
fn probe_local<S: CredentialStore>(
    store: &S,
    url: Option<&str>,
    api_key_env: Option<&str>,
    model_id: Option<&str>,
    output: OutputMode,
) -> Result<CliOutcome, CliError> {
    // Phase 1 — resolve and validate the target endpoint, for BOTH branches,
    // before anything else. Usage validation must precede env resolution so
    // scripts keying on the exit-code contract see the usage error (2) rather
    // than the --api-key-env failure (1) when both are wrong. The `--url`
    // branch already did this; the stored-base_url branch resolved
    // `--api-key-env` first and only checked loopback afterwards, so
    // `probe-local --api-key-env MISSING` exited 1 where the contract says 2.
    // Resolving the target first for both branches makes the ordering a
    // property of the function rather than of one branch.
    let active = match url {
        Some(url) => {
            if !is_loopback_url(url, UrlOrigin::Argument)? {
                return Err(CliError::usage(
                    "probe-local refuses non-loopback urls; pass a 127.0.0.1, ::1 or localhost endpoint",
                ));
            }
            None
        }
        None => {
            let prefs = plain_prefs();
            let model = prefs
                .active_model()
                .cloned()
                .ok_or_else(|| CliError::failed("no active model to probe"))?;
            if !is_loopback_url(&model.base_url, UrlOrigin::StoredConfig)? {
                // Round-37 review: "pass --url" sent the user in a circle —
                // the --url value hits the identical loopback guard. Name
                // the rule instead of the dead-end action.
                return Err(CliError::usage(format!(
                    "the active model base_url {} is not a loopback endpoint; probe-local \
                     probes loopback endpoints only — pass --url with a loopback address",
                    // Same collapse discipline the human rows for the same
                    // value use: the stored base_url is user-supplied and a
                    // control character here would forge the stderr message
                    // (round-44 review).
                    collapse_control_characters(&model.base_url)
                )));
            }
            Some(model)
        }
    };
    // Phase 2 — only now resolve the explicit key override, whose failures
    // are host failures (exit 1).
    let explicit_key = match api_key_env {
        Some(var) => {
            // Same distinction `resolve_secret` draws (and its comment
            // justifies): a set-but-non-UTF-8 variable reported as "not
            // set" sends the user hunting for a missing export when the
            // variable exists but carries undecodable bytes.
            let value = std::env::var(var).map_err(|error| match error {
                std::env::VarError::NotUnicode(_) => CliError::failed(format!(
                    "probe-local: api key environment variable {var} is set but not valid UTF-8"
                )),
                _ => CliError::failed(format!(
                    "probe-local: api key environment variable {var} is not set"
                )),
            })?;
            // A set-but-empty variable would be filtered out by apply_bearer
            // and silently downgrade to an unauthenticated probe, which then
            // misclassifies an authenticated local server as `generic` —
            // exactly what the explicit-key lane exists to prevent.
            if value.trim().is_empty() {
                return Err(CliError::failed(format!(
                    "probe-local: api key environment variable {var} is set but empty"
                )));
            }
            Some(value)
        }
        None => None,
    };
    // Phase 3 — the `--model ID` lane: the GUI's `model_id` parameter, read
    // through the same `credential_ref` -> credential store resolution as
    // `resolve_saved_model_key(Some(id))`. An unknown id FAILS here rather
    // than degrading to an anonymous probe (which the GUI's `.ok().flatten()`
    // would do): probing without the credential the caller named is how the
    // misclassification this flag exists to prevent comes back.
    let named_model_key = match model_id {
        Some(id) => {
            // Round-40 review: this row renders ok/code/detail/http_status
            // only, so it loads prefs WITHOUT the all-models keychain
            // refresh (`safe_prefs`) its rows never render — the same
            // conversion the round-39 review applied to `test_connection`
            // and the active-model arm; the key resolves for exactly this
            // one model via the honest resolver below (round-49 review:
            // an unreachable OS keyring must report
            // `credential_unavailable`, not "no stored api key" — the key
            // may well exist where this process cannot read it).
            let prefs = plain_prefs();
            let model = find_model(&prefs, id)?;
            // Keyless parity (round-5 review): a record that declares the
            // endpoint keyless probes credential-free — the declaration, not
            // the keyring, decides the posture, exactly like `models test`
            // and the GUI probe ladder (a residual stored credential from a
            // hand-edited settings.json is never presented, and the clean
            // declared state must proceed anonymously instead of tripping
            // the missing-key error below).
            if model.declares_keyless_auth() {
                None
            } else {
                let key =
                    resolve_honest_saved_key(store, &model)?.filter(|key| !key.trim().is_empty());
                if key.is_none() {
                    return Err(CliError::failed(format!(
                        "probe-local: model {id} has no stored api key to present"
                    )));
                }
                key
            }
        }
        None => None,
    };
    let (target, bearer) = match active {
        // An authenticated local endpoint 401s every signature probe and
        // misclassifies as generic without an explicit credential (the GUI
        // form-key lane, or `--model` for a saved one).
        None => (
            url.expect("the explicit-url branch sets active to None")
                .to_owned(),
            explicit_key.or(named_model_key),
        ),
        Some(model) => {
            let bearer = match explicit_key {
                // A probe-time `--api-key-env` is the caller's explicit
                // instruction to present one key, so it outranks even the
                // declaration (the record posture governs stored
                // credentials, not deliberate probe overrides).
                Some(key) => Some(key),
                // Keyless parity (round-5 review): the declaration
                // short-circuits BEFORE the stored-credential read —
                // mirroring `models test` above and the GUI probe ladder.
                None if model.declares_keyless_auth() => None,
                None => {
                    // Swallowing a keychain failure here would turn every
                    // signed request into a 401 and classify a working
                    // server as `generic` — surface it instead. Round-49
                    // review: the honest resolver keeps an unreachable OS
                    // keyring from degrading a miss into an anonymous probe
                    // (the endpoint's 401 would misclassify it) — it fails
                    // as `credential_unavailable` like every other lane.
                    resolve_honest_saved_key(store, &model)?.filter(|key| !key.trim().is_empty())
                }
            };
            (model.base_url, bearer)
        }
    };
    let authenticated = bearer.is_some();
    let kind = select_local_server_kind_from_hits(&probe_candidates(&target, bearer.as_deref()));
    // The human lines collapse the target like every other untrusted cell
    // (`models list`/`show`): WHATWG URL parsing strips interior control
    // characters before the loopback gate, so a stored
    // `http://127.0.0.1:8000/\nkind: fake` would otherwise forge human output
    // lines. JSON keeps the verbatim value (round-39 review).
    let human_url = collapse_control_characters(&target);
    // `unknown_authenticated` is not a classification, it is the absence of
    // one: the endpoint answered every signature probe with 401/403. Saying
    // so with exit 1 keeps a script from reading a kind the probe never
    // earned, and the detail names the flag that would let the next run
    // actually classify it.
    // The two failure sentinels share one rendering — the kind, the verbatim
    // url in JSON / collapsed url in human, and a per-lane detail — and exit
    // 1 so a script never reads a kind the probe did not earn. Only the
    // unknown-authenticated lane carries the `authenticated` fact; the key
    // stays absent from the probe-failed row.
    if kind == LOCAL_KIND_PROBE_FAILED || kind == LOCAL_KIND_UNKNOWN_AUTHENTICATED {
        let authenticated_fact =
            (kind == LOCAL_KIND_UNKNOWN_AUTHENTICATED).then_some(authenticated);
        let detail = match authenticated_fact {
            None => {
                "a local-server probe failed unexpectedly, so the round was \
                 incomplete; rerun the probe (if it repeats, the server's behavior on one \
                 of the probed endpoints is crashing the probe)"
            }
            Some(true) => {
                "the endpoint rejected the credential that was presented (401/403), \
                 so no server signature could be read"
            }
            Some(false) => {
                "the endpoint requires authentication (401/403); rerun with \
                 --model <id> or --api-key-env <var> so the probe can present a credential"
            }
        };
        let mut json = serde_json::json!({ "url": target, "kind": kind });
        if let Some(authenticated_fact) = authenticated_fact {
            json["authenticated"] = serde_json::Value::Bool(authenticated_fact);
        }
        json["detail"] = serde_json::Value::from(detail);
        let text = render(
            output,
            format!("url: {human_url}\nkind: {kind}\ndetail: {detail}"),
            &json,
        );
        return Ok(CliOutcome {
            exit_code: ExitCode::Failed,
            stdout: text,
        });
    }
    let text = render(
        output,
        format!("url: {human_url}\nkind: {kind}"),
        &serde_json::json!({ "url": target, "kind": kind }),
    );
    Ok(success(text))
}

// ---------------------------------------------------------------------------
// Endpoint model discovery (models discover). Mirrors the GUI's
// core::endpoint_discovery ladder; not covered by live tests.
// ---------------------------------------------------------------------------

/// The three facts a listing row can carry about WHERE a length came from.
/// The GUI also back-fills from its model-length catalog; the CLI never does
/// (the catalog lives in the app-private `core` module and is not reachable
/// from this crate), so every value serialized here is `endpoint`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ModelFactSource {
    Endpoint,
    /// Kept for vocabulary parity with the GUI's `ModelFactSource` (its
    /// catalog back-fill serializes this string); the CLI never fabricates a
    /// catalog fact, so nothing constructs it today.
    #[allow(dead_code)]
    Catalog,
}

impl ModelFactSource {
    fn as_str(self) -> &'static str {
        match self {
            Self::Endpoint => "endpoint",
            Self::Catalog => "catalog",
        }
    }
}

/// The stable status vocabulary of the GUI's `EndpointModelsListing`
/// (snake_case on the wire), consumed by scripts through `--json`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ListingStatus {
    Listed,
    AuthRequired,
    Unsupported,
    Error,
}

impl ListingStatus {
    fn as_str(self) -> &'static str {
        match self {
            Self::Listed => "listed",
            Self::AuthRequired => "auth_required",
            Self::Unsupported => "unsupported",
            Self::Error => "error",
        }
    }
}

/// One discovered model. Field names are the GUI's `DiscoveredModel` DTO so
/// the `--json` rows parse identically on both surfaces; `context_from` /
/// `output_from` are present exactly when the corresponding length is (the
/// CLI never fabricates a `Catalog` source).
#[derive(Clone, Debug, PartialEq, Eq)]
struct DiscoveredModel {
    id: String,
    context_window_tokens: Option<u32>,
    context_from: Option<ModelFactSource>,
    max_output_tokens: Option<u32>,
    output_from: Option<ModelFactSource>,
    /// Only meaningful for the local Ollama / LM Studio lanes (`/api/ps`
    /// membership, `/api/v0/models` `state`); remote listings leave it
    /// `None` like the GUI does for unknown-state endpoints.
    loaded: Option<bool>,
    /// anthropic `display_name` / gemini `displayName`; the OpenAI shapes
    /// have no display title.
    title: Option<String>,
}

impl DiscoveredModel {
    fn to_json(&self) -> serde_json::Value {
        serde_json::json!({
            "id": self.id,
            "context_window_tokens": self.context_window_tokens,
            "context_from": self.context_from.map(ModelFactSource::as_str),
            "max_output_tokens": self.max_output_tokens,
            "output_from": self.output_from.map(ModelFactSource::as_str),
            "loaded": self.loaded,
            "title": self.title,
        })
    }
}

/// The CLI's `EndpointModelsListing` twin: same field names, same snake_case
/// status/source vocabulary, same `Option`-as-null JSON shape a plain serde
/// derive would produce on the GUI side. Serialized by hand because this
/// crate depends on `serde_json` only (no serde derive), the same way every
/// other JSON payload in this module is built.
#[derive(Clone, Debug, PartialEq, Eq)]
struct EndpointModelsListing {
    status: ListingStatus,
    http_status: Option<u16>,
    /// Transport class of a failed request ("timeout" | "dns" | "connect" |
    /// "network", the GUI discovery lane's own vocabulary, classified in its
    /// is_timeout → is_dns → is_connect order); `None` unless the failure
    /// happened below HTTP.
    transport: Option<&'static str>,
    /// The local server kind when the loopback/private short-circuit fired
    /// (the same strings `models probe-local` reports). The two probe-local
    /// honesty sentinels are NOT server kinds themselves, but the short-
    /// circuit carries the DETECTED kind on every outcome — `generic` for
    /// the all-miss sentinel (round-5 review minor: this comment used to
    /// claim `None`, which never happens on the local branch; the wire
    /// always carries `"server_kind":"generic"` there).
    server_kind: Option<&'static str>,
    models: Vec<DiscoveredModel>,
    truncated: bool,
}

impl EndpointModelsListing {
    fn to_json(&self) -> serde_json::Value {
        serde_json::json!({
            "status": self.status.as_str(),
            "http_status": self.http_status,
            "transport": self.transport,
            "server_kind": self.server_kind,
            "models": self.models.iter().map(DiscoveredModel::to_json).collect::<Vec<_>>(),
            "truncated": self.truncated,
        })
    }
}

fn listed_listing(models: Vec<DiscoveredModel>, truncated: bool) -> EndpointModelsListing {
    EndpointModelsListing {
        // A listed answer carries no http_status: the GUI's listing assembly
        // clears it (the status code is redundant once the body parsed), and
        // the two surfaces must serialize identically.
        status: ListingStatus::Listed,
        http_status: None,
        transport: None,
        server_kind: None,
        models,
        truncated,
    }
}

fn auth_listing(http_status: u16) -> EndpointModelsListing {
    EndpointModelsListing {
        status: ListingStatus::AuthRequired,
        http_status: Some(http_status),
        transport: None,
        server_kind: None,
        models: Vec::new(),
        truncated: false,
    }
}

fn unsupported_listing(http_status: Option<u16>) -> EndpointModelsListing {
    EndpointModelsListing {
        status: ListingStatus::Unsupported,
        http_status,
        transport: None,
        server_kind: None,
        models: Vec::new(),
        truncated: false,
    }
}

fn error_listing(
    http_status: Option<u16>,
    transport: Option<&'static str>,
) -> EndpointModelsListing {
    EndpointModelsListing {
        status: ListingStatus::Error,
        http_status,
        transport,
        server_kind: None,
        models: Vec::new(),
        truncated: false,
    }
}

/// Positive-u32 gate for self-reported endpoint values: outside the u32
/// range, zero, negative and non-numeric values all read as "undeclared"
/// (`as u32` truncation would turn a corrupted 2^32 into a real-looking 0).
/// Same rule as the GUI probes' `parse_positive_u32`.
fn discovery_positive_u32(value: &serde_json::Value) -> Option<u32> {
    u32::try_from(value.as_u64()?)
        .ok()
        .filter(|limit| *limit > 0)
}

/// Whether the discovery ladder may take the local short-circuit for this
/// base_url. Mirrors the GUI's `base_url_uses_local_or_private` exactly:
/// loopback (localhost / 127.0.0.0/8 / ::1), RFC1918 private ranges
/// (10/8, 172.16/12, 192.168/16), and the Docker Desktop host aliases.
/// A public base_url saved with a local-looking prefix must not receive
/// native probes here either — the parse is on the URL's HOST, not on any
/// textual prefix.
fn is_local_or_private_base_url(raw: &str) -> bool {
    reqwest::Url::parse(raw)
        .ok()
        .and_then(|url| url.host_str().map(str::to_string))
        .is_some_and(|host| {
            let host = host
                .trim_start_matches('[')
                .trim_end_matches(']')
                .trim_end_matches('.');
            if host.eq_ignore_ascii_case("localhost") {
                return true;
            }
            if host.eq_ignore_ascii_case("host.docker.internal")
                || host.eq_ignore_ascii_case("host.lima.internal")
                || host.eq_ignore_ascii_case("host.orbstack.internal")
                || host.ends_with(".docker.internal")
            {
                return true;
            }
            let Ok(address) = host.parse::<std::net::IpAddr>() else {
                return false;
            };
            if address.is_loopback() {
                return true;
            }
            match address {
                std::net::IpAddr::V4(v4) => v4.is_private(),
                std::net::IpAddr::V6(_) => false,
            }
        })
}

/// Transport class of a failed discovery request, from reqwest's structured
/// flags plus the error SOURCE CHAIN (round-3 review minor) rather than its
/// top-level `Display` — the display embeds the full URL (userinfo included)
/// and this lane's error rows must carry NEITHER the raw text NOR the URL NOR
/// the key, so the classification never reads the top-level text at all. The
/// `tls` arm (the GUI's `transport_class` gained it in round 2) walks the
/// error's `source()` chain via the shared
/// `pinvou3_lib::model_probe::error_chain_looks_like_tls`: certificate facts
/// live in the inner rustls/hyper error texts, never in the top-level
/// Display, so a host whose URL merely CONTAINS "ssl" cannot bias the class.
/// Vocabulary is the discovery lane's own short table
/// ("timeout" | "dns" | "connect" | "tls" | "network", shared with the GUI's
/// `core::endpoint_discovery` transport_class — NOT the monitor facade's
/// longer `dns_failed`/`connection_refused` codes, which feed different
/// consumers). Order mirrors the GUI ladder (timeout → dns → tls →
/// connect → network; round-4 review M1 moved tls AHEAD of connect):
/// `is_dns` MUST precede the connect flag — hyper-util files resolver
/// failures under its Connect kind — and the tls chain scan must precede
/// `is_connect` for the same underlying reason: reqwest's `is_connect()`
/// walks the source chain too, and hyper-util files the TLS handshake under
/// its Connect kind, so a real certificate failure answers
/// `is_connect() == true` and would never reach the tls arm.
fn discovery_transport_class(error: &reqwest::Error) -> &'static str {
    discovery_transport_class_from_flags(
        error.is_timeout(),
        error.is_dns(),
        error.is_connect(),
        error,
    )
}

/// The flag+chain core of [`discovery_transport_class`], split out for the
/// same reason the app's `transport_code_for` takes booleans:
/// `reqwest::Error` has no public constructor, so the ARM ORDER — the
/// contract this lane shares with the GUI — is pinned by feeding the core
/// synthetic error chains (the same construction the app-side
/// `tls_class_walks_source_chain_not_top_level_display` test uses); the
/// wrapper above is only the four flag reads.
fn discovery_transport_class_from_flags(
    is_timeout: bool,
    is_dns: bool,
    is_connect: bool,
    error: &(dyn std::error::Error + '_),
) -> &'static str {
    if is_timeout {
        "timeout"
    } else if is_dns {
        "dns"
    } else if pinvou3_lib::model_probe::error_chain_looks_like_tls(error) {
        "tls"
    } else if is_connect {
        "connect"
    } else {
        "network"
    }
}

/// The anthropic-version value the GUI pins for its native-protocol probes
/// (`apply_anthropic_auth_headers`); the same literal `models test` sends.
const DISCOVER_ANTHROPIC_VERSION: &str = "2023-06-01";

/// The discovery listing body cap: 8 MiB, the GUI discovery ladder's own
/// `LISTING_BODY_CAP_BYTES` — the two surfaces must truncate the same
/// oversized answer the same way. Wider than the probe lanes'
/// [`PROBE_BODY_CAP_BYTES`] (4 MiB) because a gateway listing thousands of
/// models with extension fields is a real shape here; the timeout still
/// bounds time, this only bounds a hostile within-timeout stream.
const DISCOVER_BODY_CAP_BYTES: usize = 8 * 1024 * 1024;

/// The native anthropic/gemini ladders' TOTAL accumulated-entry cap, the
/// same-wave GUI bound (`NATIVE_LISTING_CAP`): three pages of 1000 entries
/// each is already 3000 rows a human picker must chew, so the accumulated
/// list truncates at 2000 and flags — the exact-boundary rule the
/// OpenAI-compatible lane's own 2000-entry cap applies (exactly 2000
/// entries stay unflagged, entry 2001 truncates). The native Ollama / LM
/// Studio listings have NO row cap: their `truncated` flag discloses
/// partial context facts (the show sweep), not dropped rows.
const DISCOVER_NATIVE_LISTING_CAP: usize = 2000;

/// The Ollama per-model `/api/show` sweep's overall wall-clock budget: the
/// count cap (50) bounds the LOOKUPS, but each runs on the 8s discovery
/// client, so a stalled-but-accepting server could stack the sweep into
/// minutes. 20s — the GUI discovery ladder's `OLLAMA_SHOW_BUDGET` — bounds
/// the whole sweep instead; past it the remaining entries keep their
/// undeclared context and the run reports `truncated`. (The CLI has no
/// shared show cache to consult — that part of the GUI lane is GUI-side —
/// so the budget is the only bound the two surfaces share verbatim.)
const DISCOVER_OLLAMA_SHOW_BUDGET: Duration = Duration::from_secs(20);

/// The Bing probe's search endpoint, the same base URL the engine's built-in
/// search sends. The engine lane (`CodeWhale`'s `run_bing_search`) is
/// dual-channel since its RSS-first change, and the probe mirrors that lane's
/// request sequence ([`run_bing_probe_at`]) — with one deliberate omission:
/// the engine's optional `ensearch=1` relevance retry is not sent here. That
/// retry fires only when the lane already holds degenerate-but-present
/// entries, a state in which both the engine and the probe report `ok`, so
/// re-probing live Bing for it would add requests without adding diagnostic
/// truth.
///
/// 1. RSS channel first: `<endpoint>?q=...&format=rss` (RSS 2.0 `<item>`
///    entries). A transport error, a non-2xx status, or a body that is not a
///    result-shaped RSS feed does NOT fail the probe — the engine treats the
///    RSS channel as an optimization, not a requirement, and so does the
///    probe.
/// 2. HTML channel: the bare endpoint (the classic HTML SERP,
///    `<li class="b_algo">`) — requested for a transport error, a non-2xx
///    status, a body that cannot be read or exceeds the 4 MiB cap, a
///    sniff-shaped body with zero results, or a blank body. A non-RSS,
///    marker-free body is NOT re-requested: like the engine's
///    `html_body` carry, it is judged by the HTML verdict directly (results
///    → `ok`, a clean resultless page → `http_error`), so the probe's final
///    row can never be green while the engine's carried-body parse comes up
///    empty.
/// 3. One short-circuit: an RSS-channel body that fails the engine's RSS
///    sniff (`looks_like_bing_rss`: an `<rss` root, or `<item>`+`<link`
///    when an intermediary trimmed the XML prologue) AND carries a
///    bot-challenge marker fails immediately (`challenge_page`) — the
///    engine reports the challenge only on a body that is both not-RSS-
///    shaped and marker-carrying, instead of re-hammering the same blocked
///    fingerprint down the HTML channel, and so must the probe, or the old
///    single-request lie returns (an HTML lane that answers while the
///    engine short-circuits would be reported green against a red engine).
///
/// Every request also carries the engine's full header fingerprint: the
/// engine's `bing_get` sends `Accept` and `Accept-Language` on every Bing
/// request (its client adds the User-Agent at build time), so the probe
/// sends the same three headers per request — [`BING_PROBE_USER_AGENT`],
/// [`BING_PROBE_ACCEPT`] and [`BING_PROBE_ACCEPT_LANGUAGE`] below — or
/// bing.com can serve the probe a different page than the search lane
/// actually gets.
///
/// The mirror is ISOMORPHIC APPROXIMATION, not parse equivalence: the probe
/// never parses entries, it recognizes shapes (`body_carries_result_element`,
/// `body_looks_like_bing_rss`, `body_carries_challenge_markers`), so exotic
/// bodies can still classify differently at the margins. What keeps the two
/// lanes honest is the hand-sync: these literals are copied from the engine's
/// `BING_ENDPOINT` (`CodeWhale/crates/tui/src/tools/web_search.rs`),
/// `BING_PROBE_USER_AGENT` from its client's `BROWSER_USER_AGENT` and the
/// request headers from its `bing_get`
/// (`CodeWhale/crates/tui/src/tools/web/scrape.rs`), and the probe's channel
/// order, fallback conditions and challenge short-circuit replicate
/// `run_bing_search`. Change the engine lane and this block together — or
/// neither; the literal-pin tests in this module are the review canary.
const BING_SEARCH_ENDPOINT: &str = "https://www.bing.com/search";

/// The engine's pinned Safari 17 request fingerprint. The engine's Bing
/// client sends this UA and gets result-shaped answers for it; this probe
/// must present the SAME fingerprint on BOTH channels or bing.com can serve
/// these requests a different page (consent/captcha/no results) than the
/// search lane actually gets, and the shape checks would misreport a working
/// (or broken) search. Hand-copied from the engine's `BROWSER_USER_AGENT`
/// (`CodeWhale/crates/tui/src/tools/web/scrape.rs`) — change both or
/// neither; the literal-pin tests in this module are the review canary.
/// Per-request header on purpose: the shared [`search_probe_client`] stays
/// untouched so the API providers' lane keeps its default UA.
const BING_PROBE_USER_AGENT: &str = "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/17.0 Safari/605.1.15";

/// The engine's per-request `Accept` literal: `bing_get`
/// (`CodeWhale/crates/tui/src/tools/web_search.rs`) sends it on every Bing
/// request, both channels. Hand-copied — change both or neither; the
/// literal-pin tests in this module are the review canary.
const BING_PROBE_ACCEPT: &str = "text/html,application/xhtml+xml,application/xml;q=0.9,*/*;q=0.8";

/// The engine's per-request `Accept-Language` literal, the resolved value of
/// the engine's `scrape_accept_language(None)` — the default English market
/// every Bing request carries when no market resolves (the probe pins no
/// market, so `None` is always its case). Hand-copied — change both or
/// neither; the literal-pin tests in this module are the review canary.
const BING_PROBE_ACCEPT_LANGUAGE: &str = "en-US,en;q=0.9";

/// What one discovery HTTP round produced. The failure variants carry only
/// structured facts (a status number or a transport class) — never the
/// reqwest error text, so no redaction pass can regress into leaking a URL
/// or a key through this lane.
enum DiscoveryAnswer {
    /// 2xx with a parsed JSON body and its status code.
    Json(serde_json::Value, u16),
    /// 2xx whose body is not JSON or is over the listing body cap (a captive
    /// portal, a Cloudflare interstitial): the endpoint exists but did not
    /// speak the protocol.
    Unusable(u16),
    /// 2xx whose body broke mid-stream (a proxy/VPN cut the connection): a
    /// TRANSPORT fact, not a shape verdict — the read failed after the
    /// endpoint had already answered. The GUI ladder files this under
    /// `error` with transport `network` (its `BodyReadFail::MidStream` →
    /// `ProbeOutcome::BrokenBody`) and never under `unsupported`, which
    /// would pin a retryable failure as "the endpoint does not speak
    /// discovery".
    BrokenBody(u16),
    /// Any non-2xx FINAL status. The discovery client does not follow
    /// redirects ([`discovery_client`]), so a 3xx arrives here as-is and
    /// [`discovery_status_listing`] files it under `error` — a redirect is
    /// never silently re-sent with the caller's credentials attached.
    Status(u16),
    /// Request-level failure, classified WITHOUT the error text.
    Transport(&'static str),
}

/// Sends one discovery request and reduces it to a [`DiscoveryAnswer`]. The
/// body read goes through [`DISCOVER_BODY_CAP_BYTES`], the GUI listing
/// ladder's own cap — wider than the probe lanes' 4 MiB because a gateway
/// listing thousands of models with OpenRouter-style extension fields is a
/// real shape, and truncating a legitimate listing into "not JSON" would
/// misclassify a working endpoint as unsupported.
fn discovery_send(request: reqwest::blocking::RequestBuilder) -> DiscoveryAnswer {
    let response = match request.send() {
        Ok(response) => response,
        Err(error) => return DiscoveryAnswer::Transport(discovery_transport_class(&error)),
    };
    let status = response.status().as_u16();
    if !(200..300).contains(&status) {
        return DiscoveryAnswer::Status(status);
    }
    match read_body_capped(response, DISCOVER_BODY_CAP_BYTES) {
        BodyRead::Bytes(bytes) => serde_json::from_slice(&bytes)
            .map(|value| DiscoveryAnswer::Json(value, status))
            .unwrap_or(DiscoveryAnswer::Unusable(status)),
        // A read that FAILED mid-stream is a transport break (the GUI's
        // `BodyReadFail::MidStream`), while an over-cap body is a shape the
        // endpoint chose — the two must not share a classification, or a
        // retryable proxy cut gets pinned as "endpoint does not speak
        // discovery". Truncation at the cap ends with a SHORT body that
        // simply fails the JSON parse, so it lands in `Unusable` above —
        // the same fold the GUI applies (`read_json_body_bounded`'s cap
        // stop never returns its MidStream arm).
        //
        // Round-3 review minor: a mid-body TIMEOUT splits out as transport
        // `timeout` (the GUI's `BodyReadFail::MidStreamTimeout` →
        // `ProbeOutcome::Transport("timeout")`, http None) — the retry hint
        // names the real cause instead of the generic network cut.
        BodyRead::Unreadable => DiscoveryAnswer::BrokenBody(status),
        BodyRead::UnreadableTimeout => DiscoveryAnswer::Transport("timeout"),
        BodyRead::TooLarge => DiscoveryAnswer::Unusable(status),
    }
}

/// The status-only half of the classification ladder: `Some` for every
/// non-2xx status the ladder decides on (401/403 → auth, 404/405 →
/// unsupported, everything else → error with the status kept), `None` for
/// 2xx (the caller proceeds to parse the body).
fn discovery_status_listing(status: u16) -> Option<EndpointModelsListing> {
    match status {
        401 | 403 => Some(auth_listing(status)),
        404 | 405 => Some(unsupported_listing(Some(status))),
        200..=299 => None,
        _ => Some(error_listing(Some(status), None)),
    }
}

/// Context spellings the OpenAI-compatible ladder normalizes over. When an
/// entry reports several, the TIGHTEST wins — the same only-tighten doctrine
/// the output limit applies: preferring one shape by name could adopt a cap
/// larger than another cap the same entry reported, and an over-reported
/// window lets upstream silently truncate (the conservative direction is
/// always down).
///
/// `max_context_length` is deliberately ABSENT. It is LM Studio's capability
/// ceiling — the maximum the model supports — not a window the server will
/// serve; an entry reporting only that name has NO declared context. The
/// connection-test lane refuses it for the same reason
/// (`parse_models_response_list_refuses_lmstudio_cap_alias`), the GUI's
/// native LM Studio lane reads only the loaded window, and the compat lane
/// must match: a remote entry that carried the ceiling into `discover` would
/// ride the empty-form prefill / bulk-add path into a deployment fact.
const DISCOVER_CONTEXT_FIELDS: &[&str] = &["max_model_len", "context_length", "context_window"];

/// Per-entry output limit, mirroring the GUI probes'
/// `parse_entry_output_limit`: direct `max_output_tokens` /
/// `max_completion_tokens` plus the OpenRouter gateway's
/// `top_provider.max_completion_tokens` (unlimited is null → undeclared),
/// tightest wins.
fn discovery_output_limit(item: &serde_json::Value) -> Option<u32> {
    let direct = ["max_output_tokens", "max_completion_tokens"]
        .into_iter()
        .filter_map(|field| item.get(field).and_then(discovery_positive_u32));
    let top_provider = item
        .get("top_provider")
        .and_then(|provider| provider.get("max_completion_tokens"))
        .and_then(discovery_positive_u32);
    direct.chain(top_provider).min()
}

/// One OpenAI-compatible `/models` entry → a [`DiscoveredModel`]. `loaded` /
/// `title` stay `None` (these shapes carry neither fact).
fn discovery_openai_entry(item: &serde_json::Value) -> Option<DiscoveredModel> {
    let id = item.get("id").and_then(|value| value.as_str())?.trim();
    if id.is_empty() {
        return None;
    }
    let context = DISCOVER_CONTEXT_FIELDS
        .iter()
        .filter_map(|field| item.get(*field).and_then(discovery_positive_u32))
        .min();
    let output = discovery_output_limit(item);
    Some(DiscoveredModel {
        id: id.to_owned(),
        context_window_tokens: context,
        context_from: context.map(|_| ModelFactSource::Endpoint),
        max_output_tokens: output,
        output_from: output.map(|_| ModelFactSource::Endpoint),
        loaded: None,
        title: None,
    })
}

/// Accepts `{data:[...]}` (OpenAI) AND the bare-array shape (Together): the
/// envelope key is preferred, but an array at the top level is a model list
/// all the same. `None` = neither shape (an object without `data`, a scalar,
/// ...) → the endpoint did not speak the protocol.
fn discovery_openai_entries(value: &serde_json::Value) -> Option<&Vec<serde_json::Value>> {
    value
        .get("data")
        .and_then(serde_json::Value::as_array)
        .or_else(|| value.as_array())
}

/// Parses + caps an OpenAI-compatible body: `None` when the shape is not a
/// model list, otherwise the parsed entries truncated to
/// [`DISCOVER_ENTRY_CAP`] and whether the cap cut anything off (an empty
/// array is a legal listed answer). Factored out of the network lane so the
/// cap is testable without a server. The cap stops PARSING at the bound
/// (round-5 review m1 — the app lane's per-entry break, previously the CLI
/// collected every valid row and `truncate`d after): a hostile endpoint
/// packing minimal entries into the 8 MiB body cap no longer materializes
/// ~640k rows (~130-190 MB transient) before the cut — the row phase now
/// costs the same ~2001-row bound as the app.
fn discovery_openai_models(value: &serde_json::Value) -> Option<(Vec<DiscoveredModel>, bool)> {
    const DISCOVER_ENTRY_CAP: usize = 2000;
    let entries = discovery_openai_entries(value)?;
    let mut models: Vec<DiscoveredModel> = Vec::new();
    let mut truncated = false;
    for entry in entries {
        if let Some(model) = discovery_openai_entry(entry) {
            if models.len() >= DISCOVER_ENTRY_CAP {
                truncated = true;
                break;
            }
            models.push(model);
        }
    }
    Some((models, truncated))
}

/// Builds the request for one OpenAI-compatible listing round: bearer when a
/// key was given (blank/absent stays anonymous — keyless endpoints such as
/// OpenRouter or a local server must stay reachable), plus the OpenCode
/// gateway affinity header the GUI's own model probe attaches (the Go
/// gateway rejects hand-rolled auxiliary clients without it; same gate and
/// same derivation key as `probe_openai_models`).
fn discovery_openai_request(
    client: &'static reqwest::blocking::Client,
    url: &str,
    key: Option<&str>,
    base_url: &str,
) -> reqwest::blocking::RequestBuilder {
    let mut request = apply_bearer(client.get(url), key);
    request = with_discovery_affinity(request, base_url);
    request
}

/// The OpenCode gateway session-affinity header on a raw request builder
/// (round-3 review minor: the GUI attaches it on all THREE ladders —
/// `with_opencode_session_header` at the compat, anthropic and gemini steps
/// — while the CLI only sent it on the compat lane; a gateway discovery of
/// `--wire anthropic` 400'd with MissingSessionID in the CLI where the GUI
/// was accepted). No-op off-gateway.
fn with_discovery_affinity(
    mut request: reqwest::blocking::RequestBuilder,
    base_url: &str,
) -> reqwest::blocking::RequestBuilder {
    if pinvou3_lib::model_probe::is_opencode_gateway_base_url(base_url) {
        request = request.header(
            "x-opencode-session",
            pinvou3_lib::model_probe::opencode_session_id_for("models-probe"),
        );
    }
    request
}

/// The OpenAI-compatible ladder: a single `GET {base}/models`
/// (`models_probe_url` — no `/v1` is invented; glm `/paas/v4`, Ark `/api/v3`
/// and gemini's OpenAI-compatible surface keep working because their real
/// version segment is preserved), `{data}` or bare array accepted, entry cap
/// 2000.
fn discovery_openai_listing(base_url: &str, key: Option<&str>) -> EndpointModelsListing {
    discovery_openai_listing_at(
        &pinvou3_lib::model_probe::models_probe_url(base_url.trim()),
        base_url,
        key,
    )
}

/// URL-qualified variant (the GUI ladder's `ladder_openai_url` shape): the
/// local `/v1` retry re-enters with the assembled `{base}/v1/models` while
/// the gateway-affinity decision still keys on the ORIGINAL base_url.
fn discovery_openai_listing_at(
    url: &str,
    base_url: &str,
    key: Option<&str>,
) -> EndpointModelsListing {
    let Some(client) = discovery_client() else {
        return error_listing(None, None);
    };
    let request = discovery_openai_request(client, url, key, base_url);
    match discovery_send(request) {
        DiscoveryAnswer::Transport(class) => error_listing(None, Some(class)),
        DiscoveryAnswer::Status(status) => {
            discovery_status_listing(status).unwrap_or_else(|| error_listing(Some(status), None))
        }
        DiscoveryAnswer::Unusable(status) => unsupported_listing(Some(status)),
        // The GUI's BrokenBody terminal, field for field: error with the
        // status kept AND transport `network` — a mid-stream body break is
        // retryable, never "unsupported". (A mid-body TIMEOUT now carries
        // transport `timeout` via [`DiscoveryAnswer::Transport`].)
        DiscoveryAnswer::BrokenBody(status) => error_listing(Some(status), Some("network")),
        DiscoveryAnswer::Json(value, status) => match discovery_openai_models(&value) {
            Some((models, truncated)) => listed_listing(models, truncated),
            None => unsupported_listing(Some(status)),
        },
    }
}

/// The local short-circuit's OpenAI-compatible ladder + the bare-host `/v1`
/// retry (round-3 review M4b, the GUI `ladder_openai_local` mirror): healthy
/// local vLLM / Ollama-compat servers are commonly configured as a bare
/// address where `{base}/models` 404s while the service answers at
/// `{base}/v1/models`. Only the LOCAL lanes retry (this fn is called from
/// the short-circuit branch only), only on Unsupported(404/405), and only
/// when the base does not already end `/v1`; remote roots vary (glm
/// `/paas/v4` etc.) and a blind `/v1` append would launder a real
/// "path not found" into another 404.
fn discovery_openai_listing_local(base_url: &str, key: Option<&str>) -> EndpointModelsListing {
    let trimmed = base_url.trim_end_matches('/');
    if trimmed.ends_with("/v1") {
        return discovery_openai_listing(base_url, key);
    }
    let first = discovery_openai_listing(base_url, key);
    match (&first.status, first.http_status) {
        (ListingStatus::Unsupported, Some(404 | 405)) => {
            discovery_openai_listing_at(&format!("{trimmed}/v1/models"), base_url, key)
        }
        _ => first,
    }
}

/// One anthropic `/models` page → its entries, the `has_more` flag and the
/// `after_id` cursor (the page's last entry id). Shape mismatch (`data` not
/// an array) is `None` → unsupported.
fn discovery_anthropic_page(
    value: &serde_json::Value,
) -> Option<(Vec<DiscoveredModel>, Option<bool>, Option<String>)> {
    let data = value.get("data").and_then(serde_json::Value::as_array)?;
    let models = data
        .iter()
        .filter_map(|item| {
            let id = item.get("id").and_then(|value| value.as_str())?.trim();
            if id.is_empty() {
                return None;
            }
            let context = item
                .get("max_input_tokens")
                .and_then(discovery_positive_u32);
            let output = item.get("max_tokens").and_then(discovery_positive_u32);
            // Same string handling as the GUI page parser: the display name
            // is taken verbatim (no trim / empty filter) so both surfaces
            // serialize identical rows for the same endpoint.
            let title = item
                .get("display_name")
                .and_then(|value| value.as_str())
                .map(str::to_owned);
            Some(DiscoveredModel {
                id: id.to_owned(),
                context_window_tokens: context,
                context_from: context.map(|_| ModelFactSource::Endpoint),
                max_output_tokens: output,
                output_from: output.map(|_| ModelFactSource::Endpoint),
                loaded: None,
                title,
            })
        })
        .collect::<Vec<_>>();
    let has_more = value.get("has_more").and_then(|value| value.as_bool());
    let after_id = data
        .last()
        .and_then(|item| item.get("id"))
        .and_then(|value| value.as_str())
        .map(str::to_owned);
    // Malformed/missing `has_more` is `None`, NOT `false` (round-3 review
    // minor, the GUI parser's same amendment): a malformed answer must not
    // collapse into "complete, untruncated" — the ladder ends it TRUNCATED.
    Some((models, has_more, after_id))
}

/// Whether `base_url` points at the official anthropic API host, the GUI's
/// `is_anthropic_api_url` semantics (host equals `api.anthropic.com`,
/// ASCII case-insensitive; the shared helper comes through the
/// `pinvou3_lib::model_probe` facade). A parse failure reads as
/// non-official — the same wrapper rule the GUI's string-level
/// `is_anthropic_endpoint` applies — so the caller falls to the standard
/// bearer arm instead of failing the ladder.
fn discovery_anthropic_official_host(base_url: &str) -> bool {
    reqwest::Url::parse(base_url.trim())
        .map(|url| pinvou3_lib::model_probe::is_anthropic_api_url(&url))
        .unwrap_or(false)
}

/// One anthropic ladder request: auth headers + gateway affinity, the exact
/// composition the GUI's ladder builds
/// (`with_opencode_session_header(apply_anthropic_auth_headers(...))` over
/// its host split). Auth follows the host: ONLY the official
/// api.anthropic.com host authenticates with `x-api-key` +
/// `anthropic-version` (its API rejects Bearer); ANY other host — a
/// LiteLLM-style proxy, a corporate relay, a gateway — takes the key as a
/// standard bearer credential (round-4 review M6: the unconditional
/// `x-api-key` made every non-official anthropic-protocol endpoint look
/// unauthenticated unless it also happened to read the custom header);
/// keyless sends no auth header in either arm. Factored out of
/// [`discovery_anthropic_listing`] so the header contract is inspectable
/// without a network (the same seam `connection_probe_request` uses).
/// Pagination queries are applied by the caller on the returned builder.
fn discovery_anthropic_request(
    client: &'static reqwest::blocking::Client,
    url: String,
    key: Option<&str>,
    base_url: &str,
) -> reqwest::blocking::RequestBuilder {
    let mut request = client.get(url);
    match key.map(str::trim).filter(|key| !key.is_empty()) {
        Some(key) if discovery_anthropic_official_host(base_url) => {
            request = request
                .header("x-api-key", key)
                .header("anthropic-version", DISCOVER_ANTHROPIC_VERSION);
        }
        Some(key) => request = request.bearer_auth(key),
        None => {}
    }
    with_discovery_affinity(request, base_url)
}

/// The anthropic ladder: `GET {normalized base}/v1/models?limit=1000`
/// (a configured root already ending in `/v1` appends directly), with the
/// host-split auth headers of [`discovery_anthropic_request`],
/// paginating with `has_more` + `after_id` up to THREE pages and a
/// [`DISCOVER_NATIVE_LISTING_CAP`]-entry total cap; either bound ending the
/// run early is the `truncated` flag, never a silent loss.
fn discovery_anthropic_listing(base_url: &str, key: Option<&str>) -> EndpointModelsListing {
    const DISCOVER_ANTHROPIC_PAGE_CAP: usize = 3;
    let Some(client) = discovery_client() else {
        return error_listing(None, None);
    };
    // The messages-endpoint normalization rule (`anthropic_messages_url`):
    // a configured root already ending in `/v1` appends directly, anything
    // else gets `/v1` — the official preset upstream
    // (`https://api.anthropic.com`) has its list at `/v1/models`.
    let trimmed = base_url.trim().trim_end_matches('/');
    let base = if trimmed.ends_with("/v1") {
        trimmed.to_owned()
    } else {
        format!("{trimmed}/v1")
    };
    let mut models = Vec::new();
    let mut after_id: Option<String> = None;
    for page in 1..=DISCOVER_ANTHROPIC_PAGE_CAP {
        let mut request =
            discovery_anthropic_request(client, format!("{base}/models"), key, base_url)
                .query(&[("limit", "1000")]);
        if let Some(after) = after_id.as_deref() {
            request = request.query(&[("after_id", after)]);
        }
        match discovery_send(request) {
            DiscoveryAnswer::Transport(class) => return error_listing(None, Some(class)),
            DiscoveryAnswer::Status(status) => {
                return discovery_status_listing(status)
                    .unwrap_or_else(|| error_listing(Some(status), None));
            }
            DiscoveryAnswer::Unusable(status) => return unsupported_listing(Some(status)),
            DiscoveryAnswer::BrokenBody(status) => {
                return error_listing(Some(status), Some("network"));
            }
            DiscoveryAnswer::Json(value, status) => {
                let Some((page_models, has_more, after)) = discovery_anthropic_page(&value) else {
                    return unsupported_listing(Some(status));
                };
                models.extend(page_models);
                // The total-entry cap: past it the accumulated list is
                // truncated and flagged (the GUI's NATIVE_LISTING_CAP),
                // never silently extended.
                if models.len() > DISCOVER_NATIVE_LISTING_CAP {
                    models.truncate(DISCOVER_NATIVE_LISTING_CAP);
                    return listed_listing(models, true);
                }
                // Round-3 review minor, the GUI ladder's same three-way
                // split: `Some(false)` completes the listing; a malformed
                // or missing `has_more` (`None`) ends TRUNCATED without
                // blindly probing another page; `Some(true)` continues on
                // the cursor, or truncates when the page carries none.
                match has_more {
                    Some(false) => return listed_listing(models, false),
                    None => return listed_listing(models, true),
                    Some(true) => match after {
                        Some(next_after) if page < DISCOVER_ANTHROPIC_PAGE_CAP => {
                            after_id = Some(next_after);
                        }
                        _ => return listed_listing(models, true),
                    },
                }
            }
        }
    }
    listed_listing(models, true)
}

/// One gemini `/v1beta/models` page → its generateContent-capable entries and
/// the `nextPageToken` cursor. Only entries whose
/// `supportedGenerationMethods` include `generateContent` are listings-worthy
/// (embedding / aio entries cannot serve a chat model slot; the method match
/// is ASCII case-insensitive, the GUI parser's tolerance); `models/` is a
/// resource prefix, not part of the id.
fn discovery_gemini_page(
    value: &serde_json::Value,
) -> Option<(Vec<DiscoveredModel>, Option<String>)> {
    let entries = value.get("models").and_then(serde_json::Value::as_array)?;
    let models = entries
        .iter()
        .filter_map(|item| {
            // Round-3 review minor, the GUI parser's same amendment: an
            // entry WITHOUT `supportedGenerationMethods` is kept — the
            // official API always sends the field, a gateway omitting it
            // must not silently filter the whole listing down to zero rows
            // ("the endpoint has no models" for a demonstrably listing
            // endpoint). Only an explicit list WITHOUT generateContent
            // (embedding etc.) filters.
            let generates = match item
                .get("supportedGenerationMethods")
                .and_then(serde_json::Value::as_array)
            {
                Some(methods) => methods.iter().any(|method| {
                    method
                        .as_str()
                        .is_some_and(|name| name.eq_ignore_ascii_case("generateContent"))
                }),
                None => true,
            };
            if !generates {
                return None;
            }
            let name = item.get("name").and_then(|value| value.as_str())?.trim();
            let id = name.strip_prefix("models/").unwrap_or(name);
            if id.is_empty() {
                return None;
            }
            let context = item.get("inputTokenLimit").and_then(discovery_positive_u32);
            let output = item
                .get("outputTokenLimit")
                .and_then(discovery_positive_u32);
            // Verbatim like the GUI page parser (no trim / empty filter).
            let title = item
                .get("displayName")
                .and_then(|value| value.as_str())
                .map(str::to_owned);
            Some(DiscoveredModel {
                id: id.to_owned(),
                context_window_tokens: context,
                context_from: context.map(|_| ModelFactSource::Endpoint),
                max_output_tokens: output,
                output_from: output.map(|_| ModelFactSource::Endpoint),
                loaded: None,
                title,
            })
        })
        .collect::<Vec<_>>();
    let next_page_token = value
        .get("nextPageToken")
        .and_then(|value| value.as_str())
        .filter(|token| !token.is_empty())
        .map(str::to_owned);
    Some((models, next_page_token))
}

/// One gemini ladder request: `x-goog-api-key` + gateway affinity. Unlike
/// the anthropic ladder there is NO host split — the gemini API
/// authenticates with `x-goog-api-key` on every host (mirror proxies
/// included), and a keyless run sends no auth header. Factored out of
/// [`discovery_gemini_listing`] for the same inspect-without-a-network
/// seam as [`discovery_anthropic_request`]; pagination queries are applied
/// by the caller on the returned builder.
fn discovery_gemini_request(
    client: &'static reqwest::blocking::Client,
    url: String,
    key: Option<&str>,
    base_url: &str,
) -> reqwest::blocking::RequestBuilder {
    let mut request = client.get(url);
    if let Some(key) = key.map(str::trim).filter(|key| !key.is_empty()) {
        request = request.header("x-goog-api-key", key);
    }
    with_discovery_affinity(request, base_url)
}

/// The gemini ladder: a configured OpenAI-compatibility surface (`/openai`
/// suffix) is stripped to the native root, then
/// `GET {root}/v1beta/models?pageSize=1000` with the
/// [`discovery_gemini_request`] headers, paginating with `nextPageToken` up
/// to THREE pages and a [`DISCOVER_NATIVE_LISTING_CAP`]-entry total cap.
fn discovery_gemini_listing(base_url: &str, key: Option<&str>) -> EndpointModelsListing {
    const DISCOVER_GEMINI_PAGE_CAP: usize = 3;
    let Some(client) = discovery_client() else {
        return error_listing(None, None);
    };
    // The native root: a configured OpenAI-compatibility surface (`/openai`
    // suffix) is stripped, then the version segment `/v1beta` (users often
    // paste the OpenAI-compatible address `/v1beta/openai` wholesale) — the
    // GUI's `gemini_native_root` rule, in its same two-step order.
    let mut root = base_url.trim().trim_end_matches('/').to_owned();
    for suffix in ["/openai", "/v1beta"] {
        if let Some(stripped) = root.strip_suffix(suffix) {
            root = stripped.to_owned();
        }
    }
    let mut models = Vec::new();
    let mut page_token: Option<String> = None;
    for _page in 1..=DISCOVER_GEMINI_PAGE_CAP {
        let mut request =
            discovery_gemini_request(client, format!("{root}/v1beta/models"), key, base_url)
                .query(&[("pageSize", "1000")]);
        if let Some(token) = page_token.as_deref() {
            request = request.query(&[("pageToken", token)]);
        }
        match discovery_send(request) {
            DiscoveryAnswer::Transport(class) => return error_listing(None, Some(class)),
            DiscoveryAnswer::Status(status) => {
                return discovery_status_listing(status)
                    .unwrap_or_else(|| error_listing(Some(status), None));
            }
            DiscoveryAnswer::Unusable(status) => return unsupported_listing(Some(status)),
            DiscoveryAnswer::BrokenBody(status) => {
                return error_listing(Some(status), Some("network"));
            }
            DiscoveryAnswer::Json(value, status) => {
                let Some((page_models, next)) = discovery_gemini_page(&value) else {
                    return unsupported_listing(Some(status));
                };
                models.extend(page_models);
                // The total-entry cap, same exact-boundary rule as the
                // anthropic lane (the GUI's NATIVE_LISTING_CAP).
                if models.len() > DISCOVER_NATIVE_LISTING_CAP {
                    models.truncate(DISCOVER_NATIVE_LISTING_CAP);
                    return listed_listing(models, true);
                }
                match next {
                    Some(token) => page_token = Some(token),
                    None => return listed_listing(models, false),
                }
            }
        }
    }
    // The page cap ran out while a next token kept arriving: truncated.
    listed_listing(models, true)
}

/// Ollama `/api/ps` → the loaded-name set (failure or odd shape reads as
/// empty: prefer marking everything unloaded over a fabricated `true`).
fn discovery_ollama_ps_names(value: &serde_json::Value) -> std::collections::HashSet<String> {
    value
        .get("models")
        .and_then(serde_json::Value::as_array)
        .map(|models| {
            models
                .iter()
                .filter_map(|item| {
                    item.get("name")
                        .or_else(|| item.get("model"))
                        .and_then(|value| value.as_str())
                        .map(|name| name.trim().to_owned())
                })
                .filter(|name| !name.is_empty())
                .collect()
        })
        .unwrap_or_default()
}

/// Ollama `/api/ps` → loaded model → effective (`num_ctx`-applied) context.
/// Both `name` and `model` register (explicit digest pulls differ between
/// the two); non-positive / out-of-range values stay undeclared.
fn discovery_ollama_ps_contexts(
    value: &serde_json::Value,
) -> std::collections::HashMap<String, u32> {
    let mut contexts = std::collections::HashMap::new();
    if let Some(models) = value.get("models").and_then(serde_json::Value::as_array) {
        for item in models {
            let Some(context) = item.get("context_length").and_then(discovery_positive_u32) else {
                continue;
            };
            for key in ["name", "model"] {
                if let Some(name) = item
                    .get(key)
                    .and_then(|value| value.as_str())
                    .map(str::trim)
                    .filter(|name| !name.is_empty())
                {
                    contexts.insert(name.to_owned(), context);
                }
            }
        }
    }
    contexts
}

/// Ollama `/api/tags` → the downloaded-model names (ordered, deduped).
/// `None` = no `models` array (shape mismatch → unsupported), so an empty
/// downloaded list stays distinguishable from a non-Ollama answer.
fn discovery_ollama_tag_names(value: &serde_json::Value) -> Option<Vec<String>> {
    let mut names: Vec<String> = Vec::new();
    for item in value.get("models").and_then(serde_json::Value::as_array)? {
        let Some(name) = item.get("name").and_then(|value| value.as_str()) else {
            continue;
        };
        let name = name.trim();
        if !name.is_empty() && !names.iter().any(|existing| existing == name) {
            names.push(name.to_owned());
        }
    }
    Some(names)
}

/// Ollama `/api/show` → the Modelfile's `num_ctx` declaration only. The
/// `model_info.<arch>.context_length` GGUF TRAINING window is deliberately
/// NOT adopted (the GUI probes refuse it for the same reason): without an
/// explicit `num_ctx` Ollama runs the server default, which is
/// unknowable for an unloaded model — adopting the training cap would
/// over-report the window and let upstream silently truncate. The first
/// `num_ctx` line decides; a malformed value reads as undeclared (later
/// lines cannot overrule it).
fn discovery_ollama_show_context(value: &serde_json::Value) -> Option<u32> {
    let parameters = value.get("parameters").and_then(|value| value.as_str())?;
    for line in parameters.lines() {
        let mut parts = line.split_whitespace();
        if parts.next() == Some("num_ctx") {
            return parts
                .next()
                .and_then(|count| count.parse::<u64>().ok())
                .and_then(|count| u32::try_from(count).ok())
                .filter(|count| *count > 0);
        }
    }
    None
}

/// One `/api/show` follow-up for a model whose context did not come from
/// `/api/ps` (read-only metadata query; never a inference request). Any
/// failure degrades to "undeclared" — the listing must not fail because one
/// model's metadata query did.
fn discovery_ollama_query_show(
    client: &'static reqwest::blocking::Client,
    host: &str,
    key: Option<&str>,
    name: &str,
) -> Option<u32> {
    let request = apply_bearer(client.post(format!("{host}/api/show")), key)
        .json(&serde_json::json!({ "model": name }));
    match discovery_send(request) {
        DiscoveryAnswer::Json(value, _) => discovery_ollama_show_context(&value),
        _ => None,
    }
}

/// The ollama branch's three outcomes (round-3 review M4a restructure):
/// `Listed` for a usable native listing, `NotOllamaShaped` for a well-formed
/// tags round trip with no usable name list (empty list / shape drift — the
/// caller falls back to the OpenAI-compatible ladder, the historical
/// "no longer Ollama" semantics), and `Failed` for a TRANSIENT tags failure
/// re-checked and confirmed (busy 5xx / transport / auth) — reported at its
/// REAL classification, never laundered into `unsupported(404)` by a
/// compat-ladder rerun (the GUI's `ollama_native_failure` invariant:绝不把
/// 可重试的「服务端正忙」钉成「端点不支持发现」).
enum DiscoveryOllamaListing {
    Listed(Vec<DiscoveredModel>, bool),
    NotOllamaShaped,
    Failed(EndpointModelsListing),
}

/// The transient-failure recheck: one more `/api/tags` round. A 404/405 or
/// an unusable body reconfirms the fall-back semantics (404 = the kind cache
/// went stale, the server is no longer Ollama-shaped); a well-formed EMPTY
/// roster does too (an empty list is not a failure); every OTHER outcome
/// branches: the SAME transient failure twice → `Failed` at its real
/// classification, a well-formed NON-EMPTY roster → `HealthyNonEmpty` — the
/// service is still a healthy, listing Ollama and the listing probe just
/// hit a transient blip, so the native listing is retried once (round-5
/// GUI parity for the round-3 m1-6 retry arm: the CLI used to collapse
/// every well-formed recheck into the compat fallback, the round-4 M5 bug
/// class one lane over — on an `/api`-only deployment the GUI listed
/// native facts while the CLI reported compat rows or `unsupported(404)`).
enum DiscoveryOllamaRecheck {
    NotOllamaShaped,
    Failed(EndpointModelsListing),
    HealthyNonEmpty,
}

fn discovery_ollama_recheck_tags(base_url: &str, key: Option<&str>) -> DiscoveryOllamaRecheck {
    let Some(client) = discovery_client() else {
        return DiscoveryOllamaRecheck::NotOllamaShaped;
    };
    let host = strip_v1_suffix(base_url);
    let request = apply_bearer(client.get(format!("{host}/api/tags")), key);
    match discovery_send(request) {
        DiscoveryAnswer::Json(value, _) => {
            if matches!(discovery_ollama_tag_names(&value), Some(names) if !names.is_empty()) {
                DiscoveryOllamaRecheck::HealthyNonEmpty
            } else {
                DiscoveryOllamaRecheck::NotOllamaShaped
            }
        }
        DiscoveryAnswer::Unusable(_) | DiscoveryAnswer::Status(404 | 405) => {
            DiscoveryOllamaRecheck::NotOllamaShaped
        }
        DiscoveryAnswer::Status(status) => DiscoveryOllamaRecheck::Failed(
            discovery_status_listing(status).unwrap_or_else(|| error_listing(Some(status), None)),
        ),
        DiscoveryAnswer::Transport(class) => {
            DiscoveryOllamaRecheck::Failed(error_listing(None, Some(class)))
        }
        DiscoveryAnswer::BrokenBody(status) => {
            DiscoveryOllamaRecheck::Failed(error_listing(Some(status), Some("network")))
        }
    }
}

/// The ollama branch of the short-circuit: `/api/ps` (loaded state and
/// effective contexts) + `/api/tags` (the downloaded list) + per-model
/// `/api/show` `num_ctx` lookups for entries WITHOUT a context fact
/// (unloaded ones — loaded entries already carry the `/api/ps` truth). The
/// lookups are bounded at [`DISCOVER_OLLAMA_SHOW_CAP`] (taken from the FRONT
/// of the missing list) AND by the [`DISCOVER_OLLAMA_SHOW_BUDGET`]
/// wall-clock budget; either bound ending the sweep early sets `truncated`
/// (every downloaded model is still listed — the flag says the context facts
/// are partial, not that rows were dropped).
///
/// A tags round trip that fails at the transport/status level is re-checked
/// once ([`discovery_ollama_recheck_tags`], the GUI's `ollama_native_failure`
/// mirror — round-3 review M4a): a confirmed transient failure reports its
/// REAL classification instead of rerunning the compat ladder, which would
/// pin a busy Ollama as `unsupported(404)`; a healthy NON-EMPTY recheck
/// retries the native listing once (round-5 GUI parity for the round-3
/// m1-6 retry arm) — a retry that still fails falls back to the compat
/// ladder, and the retry never rechecks, so the loop is bounded at one.
fn discovery_ollama_models(base_url: &str, key: Option<&str>) -> DiscoveryOllamaListing {
    discovery_ollama_models_inner(base_url, key, true)
}

/// [`discovery_ollama_models`] minus the recheck arm: the retry path calls
/// this with `allow_recheck = false` so a still-failing retry falls back to
/// the compat ladder exactly like the GUI's "重试仍失败:回落阶梯" and the
/// failure/recheck cycle cannot loop.
fn discovery_ollama_models_inner(
    base_url: &str,
    key: Option<&str>,
    allow_recheck: bool,
) -> DiscoveryOllamaListing {
    const DISCOVER_OLLAMA_SHOW_CAP: usize = 50;
    let Some(client) = discovery_client() else {
        return DiscoveryOllamaListing::Failed(error_listing(None, None));
    };
    let host = strip_v1_suffix(base_url);
    // Loaded set and effective contexts: any failure reads as empty (all
    // unloaded, no window facts) without losing the downloaded list.
    let (loaded_names, ps_contexts) =
        match discovery_send(apply_bearer(client.get(format!("{host}/api/ps")), key)) {
            DiscoveryAnswer::Json(value, _) => (
                discovery_ollama_ps_names(&value),
                discovery_ollama_ps_contexts(&value),
            ),
            _ => Default::default(),
        };
    let value = match discovery_send(apply_bearer(client.get(format!("{host}/api/tags")), key)) {
        DiscoveryAnswer::Json(value, _) => value,
        // Round-3 review M4a: not "re-enter the compat ladder" — re-check
        // once and classify honestly (the GUI's ollama_native_failure).
        // Round-5 GUI parity: a healthy NON-EMPTY recheck retries the
        // native listing once; the retry runs without a second recheck, so
        // a still-failing retry falls back exactly like the GUI and the
        // fail/recheck cycle is bounded at one.
        _ if allow_recheck => {
            return match discovery_ollama_recheck_tags(base_url, key) {
                DiscoveryOllamaRecheck::Failed(listing) => DiscoveryOllamaListing::Failed(listing),
                DiscoveryOllamaRecheck::NotOllamaShaped => DiscoveryOllamaListing::NotOllamaShaped,
                DiscoveryOllamaRecheck::HealthyNonEmpty => {
                    match discovery_ollama_models_inner(base_url, key, false) {
                        DiscoveryOllamaListing::Listed(models, truncated) => {
                            DiscoveryOllamaListing::Listed(models, truncated)
                        }
                        // 重试仍失败:回落阶梯,与旧行为一致(瞬态不可硬钉)。
                        _ => DiscoveryOllamaListing::NotOllamaShaped,
                    }
                }
            };
        }
        _ => return DiscoveryOllamaListing::NotOllamaShaped,
    };
    let names = match discovery_ollama_tag_names(&value) {
        Some(names) if !names.is_empty() => names,
        _ => return DiscoveryOllamaListing::NotOllamaShaped,
    };
    let mut models: Vec<DiscoveredModel> = names
        .into_iter()
        .map(|name| {
            let loaded = loaded_names.contains(&name);
            let context = ps_contexts.get(&name).copied();
            DiscoveredModel {
                context_window_tokens: context,
                context_from: context.map(|_| ModelFactSource::Endpoint),
                id: name,
                max_output_tokens: None,
                output_from: None,
                loaded: Some(loaded),
                title: None,
            }
        })
        .collect();
    let missing: Vec<usize> = (0..models.len())
        .filter(|&index| models[index].context_window_tokens.is_none())
        .collect();
    let truncated = missing.len() > DISCOVER_OLLAMA_SHOW_CAP;
    // The sweep is bounded by the count cap AND a wall-clock budget: 50
    // serial 8s-timeout requests could legitimately stack into minutes for a
    // stalled-but-not-dead server, and a one-shot click must not wait that
    // out. Past the budget the sweep stops and the remainder is disclosed
    // through `truncated` — the same partial-facts semantics as the count
    // cap (the GUI's `OLLAMA_SHOW_BUDGET` check, mirrored per iteration).
    let started = std::time::Instant::now();
    for &index in missing.iter().take(DISCOVER_OLLAMA_SHOW_CAP) {
        if started.elapsed() >= DISCOVER_OLLAMA_SHOW_BUDGET {
            return DiscoveryOllamaListing::Listed(models, true);
        }
        let name = models[index].id.clone();
        if let Some(context) = discovery_ollama_query_show(client, &host, key, &name) {
            models[index].context_window_tokens = Some(context);
            models[index].context_from = Some(ModelFactSource::Endpoint);
        }
    }
    DiscoveryOllamaListing::Listed(models, truncated)
}

/// LM Studio's native REST listing → entries with `state`-derived loaded
/// facts. The only served-window fact read here is `loaded_context_length`
/// on a LOADED entry; `max_context_length` is the model's capability ("the
/// maximum the model supports"), the same fact class refused for Ollama's
/// GGUF training cap — adopting it would over-report whenever the load
/// override sits below the cap. `None` = shape not recognized (the caller
/// falls back to the OpenAI-compatible shape).
fn discovery_lmstudio_v0_models(value: &serde_json::Value) -> Option<Vec<DiscoveredModel>> {
    let data = value.get("data").and_then(serde_json::Value::as_array)?;
    let models = data
        .iter()
        .filter_map(|item| {
            let id = item.get("id").and_then(|value| value.as_str())?.trim();
            if id.is_empty() {
                return None;
            }
            let loaded = item
                .get("state")
                .and_then(|value| value.as_str())
                .map(|state| state == "loaded");
            let context = if loaded == Some(true) {
                item.get("loaded_context_length")
                    .and_then(discovery_positive_u32)
            } else {
                None
            };
            Some(DiscoveredModel {
                id: id.to_owned(),
                context_window_tokens: context,
                context_from: context.map(|_| ModelFactSource::Endpoint),
                max_output_tokens: None,
                output_from: None,
                loaded,
                title: None,
            })
        })
        .collect::<Vec<_>>();
    (!models.is_empty()).then_some(models)
}

/// The lmstudio ladder (short-circuit branch): the keyless native
/// `/api/v0/models` round first (loaded states — the GUI's
/// `probe_lmstudio_v0_only` sends no form credential either), and ANY
/// non-listing v0 outcome — a transport failure, ANY decided status
/// (404/405 legacy server, 401/403 authenticated, anything else), an
/// unusable or mid-stream-broken body, or a 2xx body that is not a usable
/// v0 shape — re-enters the KEYED local OpenAI-compatible ladder
/// ([`discovery_openai_listing_local`], the `{base}/models` +
/// `/v1/models`-on-404/405 mirror of the GUI's `ladder_openai_local`).
/// That is exactly the GUI's composition (round-4 review M5): its
/// `lmstudio_discovered` returns `None` on any v0 failure and its caller
/// falls through to the keyed compat ladder, so an authenticated LM Studio
/// LISTS there where this lane's old decided-status terminal reported
/// `auth_required` from the keyless v0 round.
fn discovery_lmstudio_listing(base_url: &str, key: Option<&str>) -> EndpointModelsListing {
    let Some(client) = discovery_client() else {
        return error_listing(None, None);
    };
    let host = strip_v1_suffix(base_url);
    let v0 = discovery_send(client.get(format!("{host}/api/v0/models")));
    if let DiscoveryAnswer::Json(value, _) = &v0
        && let Some(models) = discovery_lmstudio_v0_models(value)
    {
        return listed_listing(models, false);
    }
    // Every non-listing v0 outcome lands here (see the doc): the keyed
    // compat ladder decides, at ITS outcome's real classification — a
    // transport failure of the compat legs still surfaces as transport,
    // never laundered through the v0 round's facts.
    discovery_openai_listing_local(base_url, key)
}

/// The `server_kind` string `models discover` reports, in the GUI's kind
/// vocabulary (`endpoint_discovery::local_server_kind_str`, the same table
/// `monitor.rs` speaks): `lm_studio` with the underscore — not the
/// detector-internal `lmstudio` spelling the CLI's own kind probe computes
/// with — plus `tachyon`, which the CLI's `/v1/models` `owned_by` probe
/// detects just like the GUI's. Discover therefore reports the GUI's
/// vocabulary, not `models probe-local`'s detector-internal table (which
/// spells `lmstudio` without the underscore); the two probe-local honesty
/// sentinels are absence-of-a-classification, and the GUI's kind table
/// answers exactly that case with `generic`.
fn discovery_server_kind_str(kind: &'static str) -> &'static str {
    match kind {
        "lmstudio" => "lm_studio",
        "vllm" | "ollama" | "lm_studio" | "sglang" | "llamacpp" | "koboldcpp" | "lmdeploy"
        | "tachyon" | "dockermodelrunner" | "generic" => kind,
        LOCAL_KIND_UNKNOWN_AUTHENTICATED | LOCAL_KIND_PROBE_FAILED => "generic",
        _ => "generic",
    }
}

/// The full discovery ladder for one endpoint, mirroring the GUI's
/// `probe_endpoint_models`: the loopback/private short-circuit (native
/// ollama / lmstudio lanes, otherwise the OpenAI-compatible ladder) serves
/// the OpenAI-compatible protocol; an explicitly requested anthropic or
/// gemini protocol speaks its native ladder regardless of locality — a local
/// LiteLLM-style proxy exposing the anthropic wire must not be re-routed
/// onto an OpenAI-shaped answer just because it listens on 127.0.0.1.
///
/// Every error row carries only structured facts: a status number or a
/// transport class. The reqwest error text (URL and userinfo included) and
/// the api key never reach a `String` on this path at all.
fn run_endpoint_discovery(
    base_url: &str,
    api_key: Option<&str>,
    protocol: DiscoveryProtocol,
) -> EndpointModelsListing {
    let key = api_key.map(str::trim).filter(|key| !key.is_empty());
    match protocol {
        DiscoveryProtocol::Anthropic => discovery_anthropic_listing(base_url, key),
        DiscoveryProtocol::Gemini => discovery_gemini_listing(base_url, key),
        DiscoveryProtocol::OpenAiCompatible => {
            if !is_local_or_private_base_url(base_url) {
                return discovery_openai_listing(base_url, key);
            }
            // The local short-circuit belongs to the OpenAI-compatible
            // protocol only (the explicit native protocols above keep their
            // own ladders even on loopback). Every outcome of this branch —
            // including a fallback and the sentinels — carries the detected
            // server kind, translated into the GUI's kind vocabulary by
            // [`discovery_server_kind_str`].
            let kind = select_local_server_kind_from_hits(&probe_candidates(base_url.trim(), key));
            let mut listing = match kind {
                "ollama" => match discovery_ollama_models(base_url, key) {
                    DiscoveryOllamaListing::Listed(models, truncated) => {
                        listed_listing(models, truncated)
                    }
                    DiscoveryOllamaListing::Failed(listing) => listing,
                    DiscoveryOllamaListing::NotOllamaShaped => {
                        discovery_openai_listing_local(base_url, key)
                    }
                },
                "lmstudio" => discovery_lmstudio_listing(base_url, key),
                _ => discovery_openai_listing_local(base_url, key),
            };
            listing.server_kind = Some(discovery_server_kind_str(kind));
            listing
        }
    }
}

/// `models discover --base-url <url> [--api-key-env V] [--preset <name>]
/// [--wire <anthropic|openai|kimi|responses>] [--json]`: list the models an endpoint
/// reports, with the lengths the entries self-report. The GUI counterpart
/// (`probe_endpoint_models`) additionally back-fills missing lengths from
/// its model-length catalog; the CLI has no catalog, so `SOURCE` is always
/// `endpoint` and absent lengths simply print as `-`.
///
/// `--api-key-env` names an environment VARIABLE holding the credential,
/// the same discipline as probe-local — the keyless case is the flag's
/// omission, and the variable is read only here, at execution time.
///
/// A malformed `--base-url` is a usage error (argv is the caller's mistake,
/// the same classification `probe-local --url` applies). The protocol comes
/// from `--preset` (wins over `--wire`), else `--wire`, else the
/// OpenAI-compatible default. Exit codes: listed 0 (an empty list is still
/// a successful answer), the three failure statuses 1 with the status in
/// the output row, usage 2.
fn discover(
    base_url: &str,
    api_key_env: Option<&str>,
    preset: Option<ModelPreset>,
    wire: Option<DiscoveryProtocol>,
    json: bool,
    output: OutputMode,
) -> Result<CliOutcome, CliError> {
    if reqwest::Url::parse(base_url.trim()).is_err() {
        return Err(CliError::usage(format!(
            "pinvou models discover: --base-url is not a valid url\n{DISCOVER_USAGE}"
        )));
    }
    // Usage validation stays ahead of credential resolution (the ordering
    // `probe_local` documents): a script keying on the exit-code contract
    // must see the usage error (2) even when the named variable is also
    // missing (which would be exit 1).
    let api_key = match api_key_env {
        Some(var) => Some(resolve_discover_api_key(var)?),
        None => None,
    };
    let protocol = resolve_discovery_protocol(preset, wire);
    let listing = run_endpoint_discovery(base_url, api_key.as_deref(), protocol);
    let output = if json { OutputMode::Json } else { output };
    Ok(render_discovery_outcome(&listing, output))
}

/// The name→value step of discover's `--api-key-env`, the same contract
/// `probe_local` Phase 2 enforces (its comment justifies each branch): a
/// set-but-non-UTF-8 variable is distinct from an unset one, and a
/// set-but-empty variable fails the command — `run_endpoint_discovery`
/// filters an empty key into an anonymous round, an authenticated endpoint
/// would answer 401, and the caller would get `auth_required` with no hint
/// that the credential they named never reached the request. The failures
/// are host failures (exit 1), never usage: the flag was spelled
/// correctly, the ENVIRONMENT is wrong. Only the variable NAME may appear
/// in a message — the value never does. The value itself is trimmed, the
/// same contract [`support::resolve_secret`] documents: environment secrets
/// routinely carry a trailing newline (`read KEY < key.txt`, a file mounted
/// by a CI secret store, most `.env` loaders), and handing it on verbatim
/// sends that `\n` inside the Authorization/x-api-key header — the ladder's
/// own downstream trim hides the bug for discover, but the returned value
/// must already BE the credential, like the resolver it mirrors.
fn resolve_discover_api_key(var: &str) -> Result<String, CliError> {
    let value = std::env::var(var).map_err(|error| match error {
        std::env::VarError::NotUnicode(_) => CliError::failed(format!(
            "discover: api key environment variable {var} is set but not valid UTF-8"
        )),
        _ => CliError::failed(format!(
            "discover: api key environment variable {var} is not set"
        )),
    })?;
    // The empty check stays on the raw value (same order as
    // `resolve_secret`): a whitespace-only variable is named as empty, not
    // trimmed into a credential.
    if value.trim().is_empty() {
        return Err(CliError::failed(format!(
            "discover: api key environment variable {var} is set but empty"
        )));
    }
    Ok(value.trim().to_owned())
}

/// One human table cell for an untrusted endpoint-provided value: control
/// characters collapsed (the same hygiene every other human row applies)
/// and the column separator neutralized so a hostile model id cannot forge
/// extra columns. JSON keeps the verbatim value.
fn discovery_table_cell(value: &str) -> String {
    collapse_control_characters(value).replace('|', "/")
}

/// K/M formatting for the CONTEXT / OUTPUT table cells (decimal, like the
/// modern token-window convention: 128K = 128000): values under 1000 print
/// as-is, larger values one decimal with the trailing `.0` trimmed
/// (`8192` → `8.2K`, `128000` → `128K`, `1000000` → `1M`). A rounding carry
/// at a unit boundary steps up (`999950` → `1M`).
fn format_tokens_km(value: u32) -> String {
    let (divisor, suffix) = if value >= 1_000_000_000 {
        (1_000_000_000.0_f64, "G")
    } else if value >= 1_000_000 {
        (1_000_000.0_f64, "M")
    } else if value >= 1_000 {
        (1_000.0_f64, "K")
    } else {
        return value.to_string();
    };
    let rounded = (value as f64 / divisor * 10.0).round() / 10.0;
    if rounded >= 1000.0 {
        return match suffix {
            "K" => "1M".to_owned(),
            "M" => "1G".to_owned(),
            _ => format!("{rounded:.0}{suffix}"),
        };
    }
    let text = format!("{rounded:.1}");
    let text = text.strip_suffix(".0").map(str::to_owned).unwrap_or(text);
    format!("{text}{suffix}")
}

fn format_tokens_cell(value: Option<u32>) -> String {
    value.map_or_else(|| "-".to_owned(), format_tokens_km)
}

/// The human rendering of a listing: the table for a listed endpoint, the
/// status row + hint for every failure (the same shape the probe outcomes
/// print — the JSON row is the parseable source of truth either way).
fn render_discovery_human(listing: &EndpointModelsListing) -> String {
    if listing.status != ListingStatus::Listed {
        let mut lines = vec![format!("status: {}", listing.status.as_str())];
        if let Some(http_status) = listing.http_status {
            lines.push(format!("http_status: {http_status}"));
        }
        if let Some(transport) = listing.transport {
            lines.push(format!("transport: {transport}"));
        }
        if let Some(server_kind) = listing.server_kind {
            lines.push(format!("server_kind: {server_kind}"));
        }
        lines.push(match listing.status {
            ListingStatus::AuthRequired => {
                "hint: the endpoint rejected the request as unauthenticated; rerun with \
                 --api-key-env V"
                    .to_owned()
            }
            ListingStatus::Unsupported => {
                "hint: the endpoint did not answer with a recognized model-list protocol".to_owned()
            }
            _ => "hint: the endpoint could not be reached or failed; see transport or \
                  http_status above"
                .to_owned(),
        });
        return lines.join("\n");
    }
    let mut lines = vec!["ID | CONTEXT | OUTPUT | SOURCE".to_owned()];
    if listing.models.is_empty() {
        lines.push("the endpoint returned no models".to_owned());
    }
    for model in &listing.models {
        lines.push(format!(
            "{} | {} | {} | {}",
            discovery_table_cell(&model.id),
            format_tokens_cell(model.context_window_tokens),
            format_tokens_cell(model.max_output_tokens),
            ModelFactSource::Endpoint.as_str(),
        ));
    }
    // Cause-neutral on purpose: `truncated` covers several bounds (the
    // OpenAI-compatible entry cap, the native lanes' 2000-entry/3-page
    // caps, the Ollama show-lookup budget) — naming one cause would lie
    // about the others. The JSON row's `truncated: true` is the contract;
    // the note only discloses that it fired.
    if listing.truncated {
        lines.push("note: the listing is truncated".to_owned());
    }
    lines.join("\n")
}

/// One rendered `models discover` outcome: listed exits 0, every failure
/// status still prints its structured row but exits 1 — the exact style the
/// probe outcomes render in.
fn render_discovery_outcome(listing: &EndpointModelsListing, output: OutputMode) -> CliOutcome {
    let stdout = render(output, render_discovery_human(listing), &listing.to_json());
    CliOutcome {
        exit_code: if listing.status == ListingStatus::Listed {
            ExitCode::Success
        } else {
            ExitCode::Failed
        },
        stdout,
    }
}

// ---------------------------------------------------------------------------
// settings family
// ---------------------------------------------------------------------------

fn theme_str(theme: Theme) -> &'static str {
    match theme {
        Theme::Genesis => "genesis",
        Theme::LiquidLight => "liquid-light",
        Theme::LiquidDark => "liquid-dark",
    }
}

fn color_scheme_str(scheme: ColorScheme) -> &'static str {
    match scheme {
        ColorScheme::Light => "light",
        ColorScheme::Dark => "dark",
        ColorScheme::System => "system",
    }
}

fn mode_str(mode: Option<SerializableMode>) -> String {
    mode.map_or_else(
        || "none".to_owned(),
        |mode| match mode {
            SerializableMode::Plan => "plan".to_owned(),
            // Reachable through the settings getters: a settings.json holding
            // the legacy-field `"auto"` literal (a hand edit, or a file
            // written by this PR's own dev builds) parses leniently to
            // `Some(Auto)`, and reporting "auto" is the truth. First-party
            // writers never store Auto in the legacy field (the effective
            // getter reports the companion flag instead).
            SerializableMode::Auto => "auto".to_owned(),
            SerializableMode::Yolo => "yolo".to_owned(),
        },
    )
}

fn optional_bool_str(value: Option<bool>) -> String {
    value.map_or_else(|| "none".to_owned(), |value| value.to_string())
}

/// `settings get [key]`: with a key prints `key = value` (human) or a single
/// JSON object; without a key prints all settings as JSON (the same payload
/// the GUI `get_settings` command returns, minus plaintext keys).
///
/// The keyless dump deliberately ignores `--output`: its payload is the whole
/// nested `UserPrefs` document, which has no `key = value` rendering, so it is
/// always JSON. That is stated in `SETTINGS_USAGE` rather than left for a
/// caller to discover from output that did not change.
fn settings_get<S: CredentialStore>(
    store: &S,
    key: Option<SettingsKey>,
    output: OutputMode,
) -> Result<CliOutcome, CliError> {
    let Some(key) = key else {
        let prefs = safe_prefs(store);
        // Serialized straight to the output string. The previous shape went
        // through `to_value` and then `to_string(...).unwrap_or_default()`,
        // which converted a serialization failure into an EMPTY stdout with
        // exit 0 — a caller piping this into `jq` saw a successful run that
        // produced no settings, indistinguishable from a successful run of a
        // command that has no output. A failure to serialize the settings is
        // a host failure and must exit 1 saying so.
        let text = serde_json::to_string(&prefs)
            .map_err(|error| CliError::failed(format!("settings serialization failed: {error}")))?;
        return Ok(success(text));
    };
    // Round-48 review: the keyed arm renders only the scalar — it never
    // prints `credential_state`/`has_secret` — so the all-models keychain
    // refresh `safe_prefs` performs (one `get` per stored credential, plus
    // one per search credential) buys nothing here and can pop one keychain
    // consent dialog per configured model on an ad-hoc macOS build, to print
    // one boolean. The module's own `plain_prefs` doctrine (round-39/40)
    // names exactly this call shape. The keyless dump arm above keeps
    // `safe_prefs`: it does render `credential_state`.
    let prefs = plain_prefs();
    let (human_value, json_value) = match key {
        SettingsKey::Theme => {
            let value = theme_str(prefs.theme);
            (value.to_owned(), serde_json::json!(value))
        }
        SettingsKey::ColorScheme => {
            let value = color_scheme_str(prefs.color_scheme);
            (value.to_owned(), serde_json::json!(value))
        }
        SettingsKey::Language => (
            prefs.language.locale_tag().to_owned(),
            serde_json::json!(prefs.language.locale_tag()),
        ),
        SettingsKey::MemoryEnabled => (
            prefs.memory_enabled.to_string(),
            serde_json::json!(prefs.memory_enabled),
        ),
        SettingsKey::NotificationsEnabled => (
            prefs.notifications.enabled.to_string(),
            serde_json::json!(prefs.notifications.enabled),
        ),
        SettingsKey::NotificationsTaskCompleted => (
            prefs.notifications.task_completed.to_string(),
            serde_json::json!(prefs.notifications.task_completed),
        ),
        SettingsKey::SidebarDateGrouping => (
            prefs.sidebar.date_grouping.to_string(),
            serde_json::json!(prefs.sidebar.date_grouping),
        ),
        // Effective-mode contract: the companion `*_auto` flag wins over the
        // legacy field (the desktop resolves the same pair the same way), so
        // an explicit Auto choice reports `auto` instead of a stale legacy
        // spelling.
        SettingsKey::ModeDefaultsWork => {
            let value = if prefs.mode_defaults.work_auto {
                "auto".to_owned()
            } else {
                mode_str(prefs.mode_defaults.work)
            };
            (value.clone(), serde_json::json!(value))
        }
        SettingsKey::CodePermissionLastMode => {
            let value = if prefs.code_permission.last_mode_auto {
                "auto".to_owned()
            } else {
                mode_str(prefs.code_permission.last_mode)
            };
            (value.clone(), serde_json::json!(value))
        }
        SettingsKey::AdvancedAllowShell => (
            optional_bool_str(prefs.advanced.allow_shell),
            serde_json::json!(prefs.advanced.allow_shell),
        ),
        SettingsKey::VoiceShortcutEnabled => (
            prefs.voice_shortcut_enabled.to_string(),
            serde_json::json!(prefs.voice_shortcut_enabled),
        ),
        SettingsKey::PetEnabled => (
            prefs.pet.enabled.to_string(),
            serde_json::json!(prefs.pet.enabled),
        ),
    };
    let key_name = key.name();
    let text = render(
        output,
        format!("{key_name} = {human_value}"),
        &serde_json::json!({ key_name: json_value }),
    );
    Ok(success(text))
}

/// `settings set <key> <value>`: mutates through `UserPrefs::update_transaction`
/// so the memory-locale policy, normalization and the atomic write all run
/// exactly as for GUI saves (e.g. `memory_enabled true` under a non-zh-Hans
/// language is normalized back to false by the prefs layer).
fn settings_set(
    key: SettingsKey,
    value: SettingsValue,
    output: OutputMode,
) -> Result<CliOutcome, CliError> {
    // `update_transaction` already returns the re-parsed post-save prefs
    // (`platform/prefs/mod.rs`: `Ok(Self::load_unlocked(false))`), so the note
    // below reads THIS write's effective state. The discarded value plus a
    // fresh `UserPrefs::load()` used to be a TOCTOU — a concurrent writer
    // between the commit and the load produced a spurious or missing
    // locale-policy note — and `load()` is additionally the PERSISTING
    // variant (`load_unlocked(true)`), which re-runs `migrate_models` and
    // `migrate_plaintext_api_keys_with_store` (a keyring write path) and can
    // rewrite settings.json as a side effect of reporting one boolean.
    // The language-arm note below needs the PRE-save memory_enabled (the
    // locale policy may revert it during this very save). It's captured at
    // the top of the transaction closure — reading it with a second
    // `UserPrefs::load()` would be the persisting variant, the exact
    // keyring-write side effect this command's round-37 note rework removed.
    let mut memory_enabled_before = false;
    // Lane-default writes share the desktop's downgrade-durable sidecar
    // contract, so a CLI choice must also update `_lane_mode_defaults.json`
    // (a retained sidecar Auto bit would otherwise overlay back over this
    // write on the next desktop boot). The sidecar RMW runs inside the same
    // preferences transaction; its journal restores the prior entry when the
    // settings commit fails (same recoverable boundary as the desktop path).
    let lane_default_journal =
        std::rc::Rc::new(std::cell::RefCell::new(None::<LaneModeDefaultJournal>));
    let saved = {
        let journal_for_mutate = std::rc::Rc::clone(&lane_default_journal);
        UserPrefs::update_transaction_with_recovery(
            |prefs| {
                memory_enabled_before = prefs.memory_enabled;
                match (key, value.clone()) {
                    (SettingsKey::Theme, SettingsValue::Theme(v)) => prefs.theme = v,
                    (SettingsKey::ColorScheme, SettingsValue::ColorScheme(v)) => {
                        prefs.color_scheme = v;
                    }
                    (SettingsKey::Language, SettingsValue::Language(v)) => prefs.language = v,
                    (SettingsKey::MemoryEnabled, SettingsValue::Bool(v)) => {
                        prefs.memory_enabled = v;
                    }
                    (SettingsKey::NotificationsEnabled, SettingsValue::Bool(v)) => {
                        prefs.notifications.enabled = v;
                    }
                    (SettingsKey::NotificationsTaskCompleted, SettingsValue::Bool(v)) => {
                        prefs.notifications.task_completed = v;
                    }
                    (SettingsKey::SidebarDateGrouping, SettingsValue::Bool(v)) => {
                        prefs.sidebar.date_grouping = v;
                    }
                    // Lane-default writes follow the shared desktop pair
                    // contract (`apply_lane_mode_default`): the settings.json
                    // lane vocabulary never stores the `auto` literal, an
                    // explicit Auto choice stores the `*_auto` companion flag
                    // with a None legacy value, and every other choice -
                    // including the `none` clear - stores the legacy value,
                    // CLEARS the companion, and removes the durable sidecar key.
                    (SettingsKey::ModeDefaultsWork, SettingsValue::Mode(v)) => {
                        *journal_for_mutate.borrow_mut() =
                            Some(apply_lane_mode_default(prefs, ModeLane::Work, v)?);
                    }
                    (SettingsKey::CodePermissionLastMode, SettingsValue::Mode(v)) => {
                        *journal_for_mutate.borrow_mut() =
                            Some(apply_lane_mode_default(prefs, ModeLane::Code, v)?);
                    }
                    (SettingsKey::AdvancedAllowShell, SettingsValue::OptionalBool(v)) => {
                        prefs.advanced.allow_shell = v;
                    }
                    (SettingsKey::VoiceShortcutEnabled, SettingsValue::Bool(v)) => {
                        prefs.voice_shortcut_enabled = v;
                    }
                    (SettingsKey::PetEnabled, SettingsValue::Bool(v)) => prefs.pet.enabled = v,
                    _ => return Err("settings key/value type mismatch".to_owned()),
                }
                Ok(())
            },
            || (),
            || {
                if let Some(journal) = lane_default_journal.borrow().as_ref() {
                    if let Err(restore_error) = journal.restore() {
                        eprintln!(
                            "[pinvou-cli] restore lane-default sidecar after a failed save also failed: {restore_error}"
                        );
                    }
                }
                Ok(())
            },
        )
        .map_err(prefs_error)?
    };
    // The prefs layer may normalize a request back (the memory-locale policy
    // reverts `memory_enabled true` under a non-zh-Hans UI language); say so
    // instead of printing a plain success for a no-op.
    let note = match (&key, &value) {
        (SettingsKey::MemoryEnabled, SettingsValue::Bool(requested)) => {
            let effective = saved.memory_enabled;
            (effective != *requested).then(|| {
                // No "note: " prefix here: the human renderer adds it for
                // stderr-adjacent display, and in JSON the sentence lands in a
                // field already NAMED `note` — the old shape serialized
                // `"note": "note: ..."` (round-37 review).
                format!(
                    "the memory locale policy kept memory_enabled = {effective} (memory \
                     features require the zh-Hans UI language)"
                )
            })
        }
        // Round-41 review: the same policy silently reverts memory_enabled
        // when THIS write sets a non-zh-Hans language — disclose it exactly
        // like the direct `memory_enabled` key instead of a plain success.
        (SettingsKey::Language, _) => (memory_enabled_before && !saved.memory_enabled).then(|| {
            "the memory locale policy kept memory_enabled = false (memory \
                 features require the zh-Hans UI language)"
                .to_owned()
        }),
        _ => None,
    };
    let key_name = key.name();
    let human = match &note {
        Some(note) => format!("{key_name} updated\nnote: {note}"),
        None => format!("{key_name} updated"),
    };
    let value = match note {
        Some(note) => serde_json::json!({ "updated": key_name, "note": note }),
        None => serde_json::json!({ "updated": key_name }),
    };
    let text = render(output, human, &value);
    Ok(success(text))
}

fn search_prefs_json(prefs: &UserPrefs) -> serde_json::Value {
    let credentials: serde_json::Map<String, serde_json::Value> = prefs
        .search
        .credentials
        .iter()
        .map(|(provider, credential)| {
            (
                provider.as_str().to_owned(),
                serde_json::json!({
                    "credential_state": credential_state_str(credential.credential_state),
                    "has_secret": credential.has_secret,
                }),
            )
        })
        .collect();
    serde_json::json!({
        "provider": prefs.search.provider.as_str(),
        "enabled_providers": prefs
            .search
            .enabled_providers
            .iter()
            .map(|provider| provider.as_str())
            .collect::<Vec<_>>(),
        "credentials": credentials,
    })
}

fn search_list<S: CredentialStore>(store: &S, output: OutputMode) -> Result<CliOutcome, CliError> {
    let prefs = safe_prefs(store);
    let json = search_prefs_json(&prefs);
    let credentials = prefs
        .search
        .credentials
        .iter()
        .map(|(provider, credential)| {
            format!(
                "{}={}",
                provider.as_str(),
                credential_state_str(credential.credential_state)
            )
        })
        .collect::<Vec<_>>()
        .join(" ");
    let human = format!(
        "provider: {}\nenabled: {}\ncredentials: {}",
        prefs.search.provider.as_str(),
        prefs
            .search
            .enabled_providers
            .iter()
            .map(|provider| provider.as_str())
            .collect::<Vec<_>>()
            .join(","),
        if credentials.is_empty() {
            "none"
        } else {
            &credentials
        },
    );
    Ok(success(render(output, human, &json)))
}

/// `settings search set --provider P [--api-key-env V | --clear [--yes]]`:
/// stores or clears provider P's credential with the same bookkeeping
/// (`mark_configured` / `mark_missing`) as the GUI's search settings save
/// path.
///
/// P becomes the ACTIVE search provider only when the caller is selecting it
/// — that is, on every form except `--clear`. Clearing is a credential
/// operation on a named provider and must not move the user's search
/// backend; `--provider tavily --clear` means "forget the tavily key", not
/// "search with tavily from now on".
///
/// `--clear` deletes the stored credential, so it requires `--yes` exactly
/// like the model family's credential deletions (`models edit
/// --clear-api-key`) and `models remove` (`require_yes`).
fn search_set<S: CredentialStore>(
    store: &S,
    provider: SearchProvider,
    api_key_env: &Option<String>,
    clear: bool,
    yes: bool,
    output: OutputMode,
) -> Result<CliOutcome, CliError> {
    if provider == SearchProvider::Bing && api_key_env.is_some() {
        return Err(CliError::usage(
            "provider bing does not use an api key; it needs no configuration",
        ));
    }
    if clear {
        require_yes(yes)?;
    }
    preflight_settings_before_secret_resolution("settings search set")?;
    let secret = resolve_secret(api_key_env, false)?;
    let stored = if clear { None } else { secret };
    // Gate the clear-path keyring deletion on the provider actually holding
    // a credential reference: a never-configured provider has no keyring
    // entry, and deleting anyway errors on most keyrings — a spurious
    // warning for a no-op (the same gate `models remove` applies to its
    // credential_ref). The lookup happens INSIDE the transaction closure
    // below rather than through an extra `UserPrefs::load()` here: that load
    // is the PERSISTING variant (it re-runs the migrations, including the
    // keyring write path) and reading it before the critical section made the
    // reference a TOCTOU snapshot of a different prefs state than the one the
    // clear commits against. The reference travels to the post-commit hook
    // through a `RefCell` (both closures are `FnOnce` over the same captured
    // environment, exactly like `models remove`): round-49 review moved the
    // delete inside `update_transaction_with_post_commit`'s hook, so it runs
    // right after the save and BEFORE the settings flock releases — a
    // concurrent replacement of the same deterministic reference is then
    // totally ordered against it instead of racing a post-lock delete.
    // `cleared_stored_reference` keeps the "was a stored `credential_ref`
    // removed from settings" bit the receipt below reports (the hook consumes
    // the keyring reference, which stays None for a foreign-service pointer
    // `mark_missing` drops).
    let deferred_delete = std::cell::RefCell::new(Option::<CredentialReference>::None);
    let cleared_stored_reference = std::cell::Cell::new(false);
    // Replacing an existing key OVERWRITES it in the keyring, so the
    // rollback below must restore the previous value — deleting would
    // destroy the old secret while prefs still references it (strictly
    // worse than not rolling back). Snapshot the previous value INSIDE the
    // transaction closure, immediately before the overwrite and exactly
    // like `models edit`: only the in-transaction snapshot is guaranteed to
    // name the value this command is about to overwrite — a snapshot taken
    // before the critical section could roll a concurrent writer's rotated
    // secret back after a failed save.
    // Round-11 finding 4: a snapshot READ ERROR now REFUSES the write
    // (fail-closed, before any keyring effect) instead of being parked in
    // the rollback snapshot while `store.set` proceeded — the old ordering
    // overwrote a secret the rollback's read-error arm deliberately leaves
    // alone, the exact pre-keyring-effect refusal GUI Replace and
    // `models edit` already apply. (A verified-ABSENT previous secret is
    // still distinct from a failed read: only the absent arm's rollback
    // deletes, and its peer guard compares against exactly what this
    // transaction wrote.)
    let previous_secret =
        std::cell::RefCell::new(Option::<(CredentialReference, Option<String>)>::None);
    // The storage-normalized value THIS transaction writes, snapshotted for
    // the in-lock rollback hook (`stored` itself is still borrowed by the
    // mutate closure's `if let Some(key) = &stored`).
    let rollback_written = stored
        .as_ref()
        .map(|key| secret_for_storage(key).to_owned());
    let transaction = UserPrefs::update_transaction_with_recovery(
        |prefs| {
            // Only a caller actually SELECTING a provider switches the active
            // one. `--clear` is a credential operation: clearing a non-active
            // provider's key used to activate that provider as a side effect, so
            // `settings search set --provider tavily --clear` silently moved
            // search off whatever the user had chosen.
            if !clear {
                prefs.search.provider = provider;
            }
            if let Some(key) = &stored {
                // The STORED pointer is authoritative (round-51 review,
                // aligned with `models edit` and the Clear/Delete lanes
                // below, which already read `credential_ref`): a legacy
                // record whose `credential_ref` names a noncanonical slot
                // must have its secret overwritten — and rolled back on a
                // failed commit — THERE. Capturing, writing, or restoring
                // at the synthesized deterministic slot would orphan the
                // legacy secret and put the restored value where
                // `resolve_search_key` does not look. A first key
                // synthesizes the deterministic slot.
                // The gate's stored-pointer read is hoisted ABOVE the
                // `entry()` call: the entry's mutable borrow lives until
                // `mark_configured` below, so an immutable re-read between
                // the two is an E0502.
                let has_stored_pointer = prefs
                    .search
                    .credentials
                    .get(&provider)
                    .is_some_and(|credential| credential.stored_reference(provider).is_some());
                let credential = prefs.search.credentials.entry(provider).or_default();
                let reference = credential.replace_reference(provider);
                // The capture must read the BACKEND, like `edit`'s: a plain
                // `get` is served by the process VALUE_CACHE and can answer a
                // stale secret this process wrote earlier, so a failed commit
                // would restore that instead of the peer's current value.
                let previous = store
                    .get_authoritative(&reference)
                    .map_err(|error| error.user_message())?;
                // Verified-absence refusal (review P2, the same gate the
                // `models edit` Replace arm and the desktop Replace arm
                // apply): under an active file fallback an ambiguous keyring
                // miss reads as "no previous credential", the overwrite would
                // land in the fallback file, and after the keyring heals the
                // old OS-keyring secret silently shadows the just-set key.
                // Refuse BEFORE any keyring effect, leaving the saved
                // configuration unchanged. Unlike `edit` — whose lane always
                // replaces an existing record — `search set` is an upsert, so
                // the rule fires only when the provider being replaced
                // actually holds a stored credential reference: a first-time
                // set on an unreachable keyring has no previous credential to
                // verify and must keep succeeding.
                if store.os_keyring_unreachable(&reference)
                    && (previous.is_some() || has_stored_pointer)
                {
                    return Err(PREVIOUS_CREDENTIAL_UNVERIFIED_MESSAGE.to_string());
                }
                // Normalized exactly like `models add` and the GUI
                // (`platform/prefs` `apply_model_credential`). This call site
                // used to pass `key` verbatim, so a `--api-key-env` secret with
                // a trailing newline was stored with it and every search request
                // 401'd while `settings search test` still reported
                // `configured` — see `secret_for_storage`.
                store
                    .set(&reference, secret_for_storage(key))
                    .map_err(|error| error.user_message())?;
                // Recorded only AFTER the write landed, so the rollback hook
                // rolls back exactly a write that happened (at the stored
                // slot the record names).
                *previous_secret.borrow_mut() = Some((reference.clone(), previous));
                credential.mark_configured(reference);
            }
            if clear && let Some(credential) = prefs.search.credentials.get_mut(&provider) {
                cleared_stored_reference.set(credential.credential_ref.is_some());
                *deferred_delete.borrow_mut() = credential.stored_reference(provider);
                credential.mark_missing();
            }
            Ok(())
        },
        // Runs only after `save_unlocked` succeeded, still under the prefs
        // lock — deleting first would leave the prefs entry pointing at a
        // credential that no longer exists if the save fails (a leftover
        // keyring entry is the benign direction). The same benign direction
        // applies on the way out: the prefs entry is already cleared, so a
        // keyring deletion failure warns and succeeds like `models remove`,
        // instead of reporting a failure whose only remedy (rerun) has
        // nothing left to do.
        || {
            delete_after_commit(
                store,
                deferred_delete.borrow_mut().take(),
                "credential cleared from settings, but the keyring entry could not be deleted",
            );
        },
        // Commit-failure rollback (round-11 finding 4b): runs INSIDE the
        // transaction's critical section — the previous out-of-transaction
        // restore ran after both prefs locks were released, leaving the same
        // peer-clobber window the `models add`/`edit` lanes closed with
        // their in-lock recovery hooks: a concurrent writer could commit a
        // NEWER secret for the same deterministic reference between this
        // transaction's failure and the restore, and the stale restore would
        // silently undo it. An overwrite restores the previous secret; a
        // verified-absent previous deletes; the peer guard inside
        // `restore_credential_after_failed_commit` only undoes OUR write.
        // Recovery errors are appended to the save error by the transaction
        // wrapper, never swallowed.
        || {
            let Some((reference, previous)) = previous_secret.borrow_mut().take() else {
                return Ok(());
            };
            // The shared restore (round-51 review consolidation): the same
            // peer guard and Previous/Absent arms the former local rollback
            // helper implemented inline, now single-homed with the edit lane.
            // The wording mapping is the edit lane's, clause for clause. The
            // None arm preserves the former helper's fail-safe skip
            // (wrote=None while a capture is recorded is an impossible state
            // today — both are set in the same arm — and stays a no-op).
            let Some(written) = rollback_written.clone() else {
                return Ok(());
            };
            restore_credential_after_failed_commit(
                store,
                &CredentialRestore::for_write(reference, previous, written),
            )
            .map_err(shared_restore_failure_message)
        },
    );
    // The transaction's own return value is the post-save prefs, so the
    // active provider reported below is read from the state that committed
    // rather than from a second `UserPrefs::load()`.
    let saved = transaction.map_err(prefs_error)?;
    let had_reference = cleared_stored_reference.get();
    let action = if clear {
        if had_reference {
            "cleared"
        } else {
            // Round-41 review: a keyless provider (bing) or a never-configured
            // one has no stored credential — reporting "cleared" was a
            // success-shaped no-op, against the same doctrine that refuses
            // empty edits elsewhere in this file.
            "unchanged"
        }
    } else if stored.is_some() {
        "configured"
    } else {
        "unchanged"
    };
    // `provider` names the credential that was touched; `active_provider`
    // names what search actually runs on afterwards. They differ exactly when
    // `--clear` targets a non-active provider, which is precisely the case a
    // single `provider:` line used to render ambiguously.
    let active = saved.search.provider.as_str();
    let text = render(
        output,
        format!(
            "provider: {}\ncredential: {action}\nactive_provider: {active}",
            provider.as_str()
        ),
        &serde_json::json!({
            "provider": provider.as_str(),
            "credential": action,
            "active_provider": active,
        }),
    );
    Ok(success(text))
}

/// `settings search test <provider>`: every provider now runs a REAL request.
///
/// It did not used to. Bing ran a live probe and the other four — 4 of the 5
/// `SearchProvider` variants — returned `{"ok":true,"code":"configured"}` the
/// moment a non-empty credential existed, without contacting anything, so a
/// revoked, expired or garbage key passed a command called `test`. The
/// contract now is: `ok: true` means the provider answered with a body its
/// own search path accepts — the HTTP status AND, for the providers that
/// report business errors in-band on a 200 (Metaso, Bocha, Baidu), the
/// body's error code ([`search_body_error`], replicated from the
/// web-search tool's per-provider checks); Bing additionally requires a
/// result-shaped body (a bare 2xx consent/captcha page stays `ok: false`)
/// — and the `verified` field says which of the two was actually
/// established.
///
/// The four API lanes are built from the request shapes the product's own
/// search tool sends (`CodeWhale/crates/tui/src/tools/web_search.rs`), not
/// from an invented API contract — see [`search_api_request_at`].
fn search_test<S: CredentialStore>(
    store: &S,
    provider: SearchProvider,
    output: OutputMode,
) -> Result<CliOutcome, CliError> {
    let probe = if provider == SearchProvider::Bing {
        run_bing_probe()
    } else {
        match resolve_search_key(store, provider) {
            // The resolver's contract: a returned key is already trimmed and
            // non-empty.
            Ok(ResolvedSearchKey::Key(key)) => {
                let Some(endpoint) = search_api_endpoint(provider) else {
                    unreachable!("Bing is routed to `run_bing_probe` before the api-key lane")
                };
                run_search_api_probe_at(provider, &key, endpoint)
            }
            // Round-16 review P2-2: a valid unmigrated legacy configuration
            // (the file stores `search.api_key` for this active provider) is a
            // DIFFERENT state from a never-configured one. Retrying this
            // read-only command cannot perform the migration the persisting
            // paths run, so the row must say so instead of the misleading
            // `no_api_key` — the remedy is one persisting save (app restart /
            // settings save), or re-storing the key with `settings search set`.
            Ok(ResolvedSearchKey::LegacyUnmigrated) => SearchProbe {
                ok: false,
                code: "legacy_key_unmigrated",
                detail: Some(format!(
                    "settings.json stores the {} api key as a legacy plaintext search.api_key \
                     field, which this read-only probe cannot migrate into the credential \
                     store; save settings once in the Pinvou app (or run `pinvou settings \
                     search set --provider {} --api-key-env <ENV_VAR>` with the same key) \
                     to migrate it, then retry",
                    provider.as_str(),
                    provider.as_str()
                )),
                verified: VERIFIED_CREDENTIAL_PRESENCE,
            },
            Ok(ResolvedSearchKey::Absent) => SearchProbe {
                ok: false,
                code: "no_api_key",
                detail: Some(format!(
                    "no api key configured for provider {}; set one with settings search set",
                    provider.as_str()
                )),
                verified: VERIFIED_CREDENTIAL_PRESENCE,
            },
            Err(error) => SearchProbe {
                ok: false,
                code: "credential_unavailable",
                detail: Some(error),
                verified: VERIFIED_CREDENTIAL_PRESENCE,
            },
        }
    };
    let json = serde_json::json!({
        "provider": provider.as_str(),
        "ok": probe.ok,
        "code": probe.code,
        "verified": probe.verified,
        "detail": probe.detail,
    });
    let mut human = format!(
        "provider: {}\nok: {}\ncode: {}\nverified: {}",
        provider.as_str(),
        probe.ok,
        probe.code,
        probe.verified,
    );
    if let Some(detail) = &probe.detail {
        human.push_str(&format!("\ndetail: {detail}"));
    }
    Ok(CliOutcome {
        exit_code: if probe.ok {
            ExitCode::Success
        } else {
            ExitCode::Failed
        },
        stdout: render(output, human, &json),
    })
}

/// A request to the provider was attempted and its outcome — a classified
/// response status, or the transport error that prevented one — is what the
/// row reports.
const VERIFIED_LIVE_PROBE: &str = "live_probe";
/// NOTHING was sent. Only the configured credential was inspected, so the row
/// says something about the CLI's own state and nothing about the provider.
const VERIFIED_CREDENTIAL_PRESENCE: &str = "credential_presence";
/// Neither: the probe could not run at all (the HTTP client would not build).
const VERIFIED_NOTHING: &str = "nothing";

struct SearchProbe {
    ok: bool,
    code: &'static str,
    detail: Option<String>,
    /// What the row's `ok` is a statement ABOUT. Without it a caller reads
    /// `ok: true` as "this key works", which is a claim only a live probe
    /// earns — see [`VERIFIED_LIVE_PROBE`] and friends.
    verified: &'static str,
}

impl SearchProbe {
    /// Adapts one answered request's `models test`-style connection
    /// classification to the search lane: the row copies the connection
    /// probe's `ok`/`code`/`detail` verbatim (the same status vocabulary, so
    /// one exit contract covers both commands) and records that a request
    /// WAS attempted and answered.
    fn from_live(probe: ConnectionProbe) -> Self {
        Self {
            ok: probe.ok,
            code: probe.code,
            detail: probe.detail,
            verified: VERIFIED_LIVE_PROBE,
        }
    }

    /// The row for a probe that could not run at all: the HTTP client would
    /// not build, so no request was sent and nothing about the provider was
    /// learned.
    fn client_error() -> Self {
        Self {
            ok: false,
            code: "client_error",
            detail: None,
            verified: VERIFIED_NOTHING,
        }
    }
}

/// The search endpoints the product actually calls, copied from
/// `CodeWhale/crates/tui/src/tools/web_search.rs` (`TAVILY_ENDPOINT`,
/// `BOCHA_ENDPOINT`, `BAIDU_ENDPOINT`) and from `run_metaso_search`'s
/// `{METASO_ENDPOINT}/search` composition. They are duplicated
/// rather than imported because the CLI does not depend on the TUI crate;
/// they must be changed together with that file.
const TAVILY_SEARCH_ENDPOINT: &str = "https://api.tavily.com/search";
const BOCHA_SEARCH_ENDPOINT: &str = "https://api.bochaai.com/v1/web-search";
const METASO_SEARCH_ENDPOINT: &str = "https://metaso.cn/api/v1/search";
const BAIDU_SEARCH_ENDPOINT: &str = "https://qianfan.baidubce.com/v2/ai_search/web_search";

/// The query a probe sends. A `test` that validates a key necessarily spends
/// one search against the provider's quota — that is the cost of the command
/// meaning what its name says — so it asks for the smallest possible result
/// set.
const SEARCH_PROBE_QUERY: &str = "pinvou";
const SEARCH_PROBE_RESULTS: u32 = 1;

/// The request timeout for a search probe, matching the product's own
/// `DEFAULT_SEARCH_TIMEOUT_MS` (15 s, `CodeWhale/crates/tui/src/tools/web/
/// contract.rs`). The 8 s used by the model-connection probe is too tight for
/// these endpoints — Baidu's AI Search in particular is model-backed — and a
/// premature `timeout` on a perfectly good key would be a false negative.
const SEARCH_PROBE_TIMEOUT: Duration = Duration::from_secs(15);

/// The pinned endpoint each provider's live probe targets, mirroring the
/// request builders in `CodeWhale/crates/tui/src/tools/web_search.rs`. `None`
/// for Bing: it has no api-key form and is routed to the scrape probe instead.
fn search_api_endpoint(provider: SearchProvider) -> Option<&'static str> {
    match provider {
        SearchProvider::Tavily => Some(TAVILY_SEARCH_ENDPOINT),
        SearchProvider::Bocha => Some(BOCHA_SEARCH_ENDPOINT),
        SearchProvider::Metaso => Some(METASO_SEARCH_ENDPOINT),
        SearchProvider::Baidu => Some(BAIDU_SEARCH_ENDPOINT),
        SearchProvider::Bing => None,
    }
}

/// Builds one provider's real search request. Every shape here — endpoint,
/// auth scheme and body — is transcribed from the corresponding builder in
/// `CodeWhale/crates/tui/src/tools/web_search.rs`: Tavily carries the key in
/// the JSON body (`api_key`), Bocha, Metaso and Baidu carry it as
/// `Authorization: Bearer <key>`. Bing has no API-key form and never reaches
/// this function.
///
/// The endpoint is a parameter (rather than read from the pinned consts via
/// [`search_api_endpoint`]) so the loopback unit tests in this module can
/// drive the same request lane without network access.
fn search_api_request_at(
    client: &reqwest::blocking::Client,
    provider: SearchProvider,
    key: &str,
    endpoint: &str,
) -> Option<reqwest::blocking::RequestBuilder> {
    let request = match provider {
        SearchProvider::Bing => return None,
        SearchProvider::Tavily => client.post(endpoint).json(&serde_json::json!({
            "api_key": key,
            "query": SEARCH_PROBE_QUERY,
            "search_depth": "basic",
            "max_results": SEARCH_PROBE_RESULTS,
        })),
        SearchProvider::Bocha => client
            .post(endpoint)
            .bearer_auth(key)
            .json(&serde_json::json!({
                "query": SEARCH_PROBE_QUERY,
                "freshness": "noLimit",
                "count": SEARCH_PROBE_RESULTS,
            })),
        SearchProvider::Metaso => client
            .post(endpoint)
            .bearer_auth(key)
            .json(&serde_json::json!({
                "q": SEARCH_PROBE_QUERY,
                "scope": "webpage",
                "size": SEARCH_PROBE_RESULTS,
            })),
        SearchProvider::Baidu => client
            .post(endpoint)
            .bearer_auth(key)
            .json(&serde_json::json!({
                "messages": [{ "role": "user", "content": SEARCH_PROBE_QUERY }],
                "search_source": "baidu_search_v2",
                "resource_type_filter": [{ "type": "web", "top_k": SEARCH_PROBE_RESULTS }],
            })),
    };
    Some(request)
}

/// Sends one API provider's search probe against the given endpoint and
/// classifies the answer with the SAME status vocabulary `models test` uses
/// (`connection_http_result`: `auth_invalid` for 401, `auth_forbidden` for
/// 403, `rate_limited` for 429, ...), so one exit contract covers both
/// commands. Transport failures go through `connection_error_result`, which
/// redacts the message.
///
/// The endpoint is a parameter (rather than read from the pinned consts via
/// [`search_api_endpoint`]) so the loopback unit tests in this module can
/// drive the whole request→classification lane through `spawn_probe_mock`
/// without network access — including the canned-body cases that cannot be
/// pointed at a real provider's 200-with-error-code answer.
fn run_search_api_probe_at(provider: SearchProvider, key: &str, endpoint: &str) -> SearchProbe {
    let Some(client) = search_probe_client() else {
        return SearchProbe::client_error();
    };
    let Some(request) = search_api_request_at(client, provider, key, endpoint) else {
        unreachable!("Bing is routed to `run_bing_probe` before the api-key lane")
    };
    match request.send() {
        Ok(response) => search_response_probe(provider, response),
        Err(error) => SearchProbe::from_live(connection_error_result(&error)),
    }
}

/// Classifies one answered search probe: the HTTP status first (same
/// vocabulary as `models test`), then — on a 2xx — the response BODY, because
/// Metaso, Bocha and Baidu answer `200 OK` with a business error code in the
/// body when the key is rejected or the quota is gone. See
/// [`search_body_error`] for the source of those checks.
fn search_response_probe(
    provider: SearchProvider,
    response: reqwest::blocking::Response,
) -> SearchProbe {
    let status = response.status();
    let probe = connection_http_result(status);
    if !probe.ok {
        return SearchProbe::from_live(probe);
    }
    // The bounded-IO rule every other probe read follows (`read_json_capped`):
    // the timeout bounds time, but a hostile endpoint can stream within it, so
    // the body is read through [`PROBE_BODY_CAP_BYTES`] instead of an
    // unbounded `text()`.
    let body = match read_body_capped(response, PROBE_BODY_CAP_BYTES) {
        // The status says success but the body never arrived: the probe
        // learned the endpoint is reachable, not that it answered cleanly.
        // (The timeout split is a discovery-lane distinction; the search
        // probe reports both as `response_unreadable`.)
        BodyRead::Unreadable | BodyRead::UnreadableTimeout => {
            return SearchProbe {
                ok: false,
                code: "response_unreadable",
                detail: Some(format!(
                    "failed to read the {} response body",
                    provider.as_str()
                )),
                verified: VERIFIED_LIVE_PROBE,
            };
        }
        // Over-cap is its own honest failure, not a parse of the truncation.
        BodyRead::TooLarge => {
            return SearchProbe {
                ok: false,
                code: "response_too_large",
                detail: Some(format!(
                    "the {} response body exceeded the probe cap ({PROBE_BODY_CAP_BYTES} bytes)",
                    provider.as_str()
                )),
                verified: VERIFIED_LIVE_PROBE,
            };
        }
        // Same decoding `text()` applies: invalid UTF-8 degrades to the
        // replacement character instead of failing the probe.
        BodyRead::Bytes(bytes) => String::from_utf8_lossy(&bytes).into_owned(),
    };
    match search_body_error(provider, &body) {
        Some((code, detail)) => SearchProbe {
            ok: false,
            code,
            detail: Some(detail),
            verified: VERIFIED_LIVE_PROBE,
        },
        None => SearchProbe::from_live(probe),
    }
}

/// Classifies a 2xx search response body by the provider's own business
/// error conventions.
///
/// SOURCE OF TRUTH: these are the minimal per-provider body checks the
/// product's web-search path applies to the SAME bodies, in
/// `CodeWhale/crates/tui/src/tools/web_search.rs` — Metaso's inline
/// `code != 0` check in `run_metaso_search` (2005 = key rejected, 3003 =
/// daily limit), `bocha_error_message` (fail on any code other than 0/200),
/// and `baidu_error_message` (fail on `error_code`/`code` other than 0).
/// They are replicated here rather than imported because those items are
/// private to the TUI crate the CLI does not depend on; the probes and the
/// search tool must classify these bodies identically or `settings search
/// test` passes keys the product's own search rejects. Tavily carries no
/// business error code on 2xx, matching `run_tavily_search`, which parses
/// the body without an error-code check.
///
/// Returns `(probe code, truthful detail)` for a body that means failure.
fn search_body_error(provider: SearchProvider, body: &str) -> Option<(&'static str, String)> {
    // A 2xx body that is not JSON at all (a captive portal or an HTML error
    // interstitial served with 200) must not pass as "no business error":
    // for the three providers with declared JSON conventions an
    // unparseable body means the probe cannot have reached the real API —
    // the same failure class the unreadable-body arm above reports. Tavily
    // carries no error-code convention, so its body stays unjudged here.
    let parsed: serde_json::Value = match serde_json::from_str(body) {
        Ok(value) => value,
        Err(_) if provider == SearchProvider::Tavily => return None,
        Err(_) => {
            return Some((
                "response_unreadable",
                "the 2xx body is not JSON (expected the provider's JSON envelope)".to_owned(),
            ));
        }
    };
    match provider {
        SearchProvider::Tavily => None,
        SearchProvider::Metaso => {
            let code = parsed.get("code").and_then(|value| value.as_i64())?;
            if code == 0 {
                return None;
            }
            // The provider controls this text, so it can echo the presented
            // key back — redact like every other remote-text render in this
            // module (round-38 review).
            let message = parsed
                .get("message")
                .and_then(|value| value.as_str())
                .map(redact_secret)
                .unwrap_or_else(|| "unknown error".to_owned());
            let message = message.as_str();
            Some(match code {
                2005 => (
                    "key_rejected",
                    format!("Metaso API key rejected (code {code}: {message})"),
                ),
                3003 => (
                    "quota_exhausted",
                    format!("Metaso daily search limit reached (code {code}: {message})"),
                ),
                _ => (
                    "provider_error",
                    format!("Metaso API error (code {code}: {message})"),
                ),
            })
        }
        SearchProvider::Bocha => {
            let code = parsed.get("code").and_then(|value| value.as_i64())?;
            if code == 0 || code == 200 {
                return None;
            }
            let message = parsed
                .get("msg")
                .or_else(|| parsed.get("message"))
                .and_then(|value| value.as_str())
                .map(redact_secret)
                .unwrap_or_else(|| "unknown error".to_owned());
            Some((
                "provider_error",
                format!("Bocha search API error (code {code}: {})", message),
            ))
        }
        SearchProvider::Baidu => {
            let code = parsed
                .get("error_code")
                .or_else(|| parsed.get("code"))
                .and_then(|value| value.as_i64())?;
            if code == 0 {
                return None;
            }
            let message = parsed
                .get("error_msg")
                .or_else(|| parsed.get("message"))
                .and_then(|value| value.as_str())
                .map(redact_secret)
                .unwrap_or_else(|| "unknown error".to_owned());
            Some((
                "provider_error",
                format!("Baidu search API error (code {code}: {})", message),
            ))
        }
        SearchProvider::Bing => None,
    }
}

fn run_bing_probe() -> SearchProbe {
    // Same lane client as the API providers: `settings search test` is one
    // command, so its Bing and API lanes share one (15 s) timeout and one
    // connection pool instead of the 8 s per-request client this lane used
    // to build on every call.
    let Some(client) = search_probe_client() else {
        return SearchProbe::client_error();
    };
    run_bing_probe_at(client, BING_SEARCH_ENDPOINT)
}

/// The Bing probe's dual-channel request lane, endpoint-parameterized so the
/// loopback unit tests in this module can drive the whole
/// request→request→classification flow without network access — the same
/// pattern `run_search_api_probe_at` uses for the API providers.
/// `run_bing_probe` passes the pinned [`BING_SEARCH_ENDPOINT`].
///
/// The channels replicate the engine's `run_bing_search` lane (see
/// [`BING_SEARCH_ENDPOINT`] for the full contract): the RSS channel first,
/// an immediate `challenge_page` verdict when that channel returns a body
/// the engine's RSS sniff rejects (`looks_like_bing_rss`: `<rss`, or
/// `<item>`+`<link` when an intermediary trimmed the XML prologue) that
/// carries a bot-challenge marker (the engine short-circuits there instead
/// of re-probing with the same blocked fingerprint), the engine's
/// carried-body path for a non-RSS, marker-free body (judged by the HTML
/// verdict without a second request, like the engine's `html_body` carry —
/// only a blank body is dropped there, so the HTML refetch can still
/// happen), and the bare-HTML channel as the fallback for everything else —
/// including sniff-shaped bodies with zero results, which the engine parses
/// and falls through from without ever consulting the markers. Whatever the
/// HTML verdict says IS the final row — its status/error detail truthfully
/// replaces whatever the RSS channel produced.
fn run_bing_probe_at(client: &reqwest::blocking::Client, endpoint: &str) -> SearchProbe {
    // Channel 1: the engine's preferred `format=rss` request (same request
    // fingerprint as the engine's `bing_get`: [`BING_PROBE_USER_AGENT`] plus
    // its Accept/Accept-Language literals).
    // Transport errors and non-2xx statuses fall through to the HTML
    // channel without failing the probe — the engine treats the RSS channel
    // as an optimization, not a requirement.
    let rss_response = client
        .get(endpoint)
        .query(&[("q", SEARCH_PROBE_QUERY), ("format", "rss")])
        .header(reqwest::header::USER_AGENT, BING_PROBE_USER_AGENT)
        .header(reqwest::header::ACCEPT, BING_PROBE_ACCEPT)
        .header(reqwest::header::ACCEPT_LANGUAGE, BING_PROBE_ACCEPT_LANGUAGE)
        .send();
    if let Ok(response) = rss_response {
        let status = response.status();
        if status.is_success() {
            // Bounded like every other probe body (`read_json_capped`): the
            // 15s client timeout bounds time, not bytes, so a hostile or
            // hijacked endpoint must not stream unbounded into memory before
            // the shape check runs. A body that cannot be read is not a
            // shape verdict — the engine falls back to the HTML channel when
            // the RSS response never completes, and so does this lane.
            // (The engine's own lane reads `text()` unbounded; the probe
            // keeps its bounded-IO rule on BOTH channels — an over-cap body
            // falls through to the refetch on channel 1 and reports
            // `http_error` on channel 2.)
            match read_body_capped(response, PROBE_BODY_CAP_BYTES) {
                BodyRead::Bytes(bytes) => {
                    // Scope note for the module's "body its own search path
                    // accepts" contract: Bing needs no key and serves
                    // consent/captcha pages with 2xx, so the HTTP status
                    // alone cannot prove searchability. The RSS shape
                    // (`<rss` root AND `<item>` entries) IS the result
                    // verdict here — shape holds, markers are unexamined,
                    // exactly like the engine judging a challenge only when
                    // a channel produced no results.
                    if body_carries_result_element(&bytes) {
                        return SearchProbe {
                            ok: true,
                            code: "ok",
                            detail: Some(format!("HTTP {}", status.as_u16())),
                            verified: VERIFIED_LIVE_PROBE,
                        };
                    }
                    // Not RSS-shaped by the engine's sniff AND carrying a
                    // challenge marker: the engine's short-circuit. The gate
                    // reads `looks_like_bing_rss` (`<rss`, or `<item>`+`<link`
                    // when an intermediary trimmed the XML prologue), NOT the
                    // stricter success needle above — a body the sniff accepts
                    // never reaches the engine's challenge check, it parses
                    // (likely zero items) and falls through to the HTML
                    // channel, so gating on the needle would short-circuit
                    // bodies the engine keeps probing. The engine reports the
                    // challenge instead of sending the same blocked
                    // fingerprint down the HTML channel; mirroring that keeps
                    // the probe green on exactly the edge where the engine
                    // errors out.
                    if !body_looks_like_bing_rss(&bytes) && body_carries_challenge_markers(&bytes) {
                        return SearchProbe {
                            ok: false,
                            code: "challenge_page",
                            detail: Some(probe_detail("challenge_page", status.as_u16())),
                            verified: VERIFIED_LIVE_PROBE,
                        };
                    }
                    // Not RSS-shaped, marker-free, and non-empty: the engine
                    // CARRIES this body into channel-2 semantics instead of
                    // refetching the bare endpoint with the same fingerprint
                    // (`html_body = Some(body)`; only a BLANK 2xx body is
                    // dropped there — carrying it would skip the HTML
                    // refetch and answer a silently empty result where the
                    // HTML channel still works). Mirroring the carry keeps
                    // this probe's verdict identical to the engine's on this
                    // body class: a results-bearing SERP served on the rss
                    // channel is `ok` with no second request, and a clean
                    // resultless page is `http_error` rather than a re-probe
                    // that could report green against a red engine.
                    if !body_looks_like_bing_rss(&bytes) && !bytes_blank(&bytes) {
                        let (ok, code) = classify_html_body(Some(&bytes));
                        return SearchProbe {
                            ok,
                            code,
                            detail: Some(probe_detail(code, status.as_u16())),
                            verified: VERIFIED_LIVE_PROBE,
                        };
                    }
                    // A blank body (the engine drops it too) or a sniff-
                    // shaped body with zero results (`<rss`, or
                    // `<item>`+`<link`): fall through to the HTML channel,
                    // like the engine.
                }
                BodyRead::Unreadable | BodyRead::UnreadableTimeout | BodyRead::TooLarge => {}
            }
        }
    }

    // Channel 2: the classic bare-HTML SERP request — the engine's fallback
    // shape, same request fingerprint as channel 1. Its outcome is the
    // probe's final answer, so the row always reflects the LAST request
    // actually sent. The engine classifies a 2xx channel-2 body that parses
    // to zero results AND carries interstitial markers as a bot challenge
    // ("Bing returned a bot challenge; check the network egress..."), so a
    // marker-carrying result-less page reports `challenge_page` here too —
    // not the generic `http_error` a blocked endpoint would otherwise hide
    // behind.
    match client
        .get(endpoint)
        .query(&[("q", SEARCH_PROBE_QUERY)])
        .header(reqwest::header::USER_AGENT, BING_PROBE_USER_AGENT)
        .header(reqwest::header::ACCEPT, BING_PROBE_ACCEPT)
        .header(reqwest::header::ACCEPT_LANGUAGE, BING_PROBE_ACCEPT_LANGUAGE)
        .send()
    {
        Ok(response) => {
            let status = response.status();
            let body = if status.is_success() {
                match read_body_capped(response, PROBE_BODY_CAP_BYTES) {
                    BodyRead::Bytes(bytes) => Some(bytes),
                    BodyRead::Unreadable | BodyRead::UnreadableTimeout | BodyRead::TooLarge => None,
                }
            } else {
                None
            };
            let (ok, code) = classify_html_body(body.as_deref());
            SearchProbe {
                ok,
                code,
                detail: Some(probe_detail(code, status.as_u16())),
                verified: VERIFIED_LIVE_PROBE,
            }
        }
        Err(error) => SearchProbe::from_live(connection_error_result(&error)),
    }
}

/// The engine's channel-2 verdict over a 2xx HTML body: a result element →
/// `ok`; zero results plus an interstitial marker → `challenge_page`;
/// anything else → `http_error`. Shared by the fallback request and the
/// carried-body path so the two verdict sites stay byte-identical.
fn classify_html_body(body: Option<&[u8]>) -> (bool, &'static str) {
    match body {
        Some(bytes) if body_carries_result_element(bytes) => (true, "ok"),
        Some(bytes) if body_carries_challenge_markers(bytes) => (false, "challenge_page"),
        _ => (false, "http_error"),
    }
}

/// The final-row detail for a channel-2 verdict: the challenge verdict names
/// the interstitial; everything else reports the status plainly.
fn probe_detail(code: &str, status: u16) -> String {
    match code {
        "challenge_page" => format!("HTTP {status}: Bing returned a bot challenge page"),
        _ => format!("HTTP {status}"),
    }
}

/// Whether a body is blank the way the engine's carry gate treats it
/// (`body.trim().is_empty()`): whitespace-only, or empty. The engine's gate
/// runs on `resp.text()`, which decodes per the response's DECLARED charset
/// (a body that is whitespace-only in its declared charset — GBK
/// `A1 A1` = U+3000, say — is blank for the engine, which then drops and
/// refetches it); this probe checks the raw bytes as UTF-8 instead, so such
/// a body counts as non-blank content and is carried. The simplification can
/// only make the probe judge a body the engine would have re-fetched
/// (pessimistic, probe-red/engine-green); it can never bless a probe-green
/// verdict over a red engine.
fn bytes_blank(bytes: &[u8]) -> bool {
    match std::str::from_utf8(bytes) {
        Ok(text) => text.trim().is_empty(),
        Err(_) => bytes.is_empty(),
    }
}

/// The Bing result-shape check, extracted so the needles stay pinned by unit
/// tests. It accepts EITHER channel's answer shape:
///
/// - HTML result page (the engine's fallback channel): the marker is the
///   17-byte fragment `<li class="b_algo` (element opener + class attribute,
///   NO closing quote), while the shipped code compared 17-byte windows
///   against the 18-byte quote-terminated literal — a length-mismatched
///   slice comparison is constant-false, which classified every genuine
///   result page as `http_error`. The fragment ends at the class value on
///   purpose: real pages append further classes (`"b_algo h-..."`) or the
///   bare quote (`"b_algo"`), so only the shared prefix is a stable needle.
/// - RSS 2.0 answer (the engine lane's PREFERRED channel): the body names an
///   `<rss` root AND carries at least one `<item>` entry. An `<rss`
///   envelope without items is the empty-channel answer the engine falls
///   back from — it must stay unshaped here too, not bless an empty result
///   set.
///
/// This needle is a SHAPE APPROXIMATION of the engine's parse, not parse
/// equivalence: the engine's `run_bing_search` dual channel (RSS
/// `format=rss` first; a valid-but-empty RSS feed, a transport error, a
/// non-2xx status or a non-RSS body all fall back to the HTML SERP; an
/// RSS-channel body its RSS sniff rejects that carries a bot-challenge
/// marker short-circuits into an error instead of falling back) parses
/// actual entries, while this check only recognizes the fragments. The two
/// lane shapes stay hand-synced with the engine (`run_bing_search`,
/// `BROWSER_USER_AGENT`, `BING_ENDPOINT` — see [`BING_SEARCH_ENDPOINT`]):
/// when the engine adds or changes a result shape, this check must follow.
fn body_carries_result_element(bytes: &[u8]) -> bool {
    html_block_has_usable_result(bytes) || rss_feed_has_usable_item(bytes)
}

/// Find the first offset of `needle` at or after `from`.
fn find_bytes_from(haystack: &[u8], from: usize, needle: &[u8]) -> Option<usize> {
    if needle.is_empty() || from >= haystack.len() {
        return None;
    }
    haystack[from..]
        .windows(needle.len())
        .position(|window| window == needle)
        .map(|at| at + from)
}

/// Parser-shaped HTML acceptance (round-20 review P2): the engine's result
/// regex captures each card block between the `<li class=\"b_algo\">`
/// opener's closing `>` and the FIRST following `</li>`, and its title regex
/// is `<h2[^>]*>.*?<a[^>]*href=\"X\"[^>]*>(T)</a>` over that block — the
/// anchor only participates when a complete `<h2>` opener PRECEDES it INSIDE
/// the same completed block, and the anchor's href may carry ordinary
/// attributes before it (`<a class=\"title\" href=...>` matches the engine's
/// `<a[^>]*href=...>`; the old literal `<a href=\"` needle rejected such
/// engine-valid markup and reported a healthy lane unhealthy — round-25
/// review P2). A heading-only card, an anchor in a `<p>`, an anchor before
/// the card's only heading, or a heading/anchor pair the card's `</li>`
/// splits apart all parse to ZERO results, so the success verdict must not
/// bless any of them (round-23/24 review P2 pinned the missing shapes).
/// Byte-level scan, same case-sensitivity as the other needles.
fn html_block_has_usable_result(bytes: &[u8]) -> bool {
    const CARD: &[u8] = b"<li class=\"b_algo";
    const HEADING: &[u8] = b"<h2";
    const ANCHOR: &[u8] = b"<a";
    const HREF_KEY: &[u8] = b"href=\"";
    const BLOCK_CLOSE: &[u8] = b"</li>";
    let mut cursor = 0;
    while let Some(card_at) = find_bytes_from(bytes, cursor, CARD) {
        cursor = card_at + CARD.len();
        // The engine's capture bounds: the opener also needs its closing
        // `>` (`[^>]*>`), and the block ends at the first `</li>` —
        // content after it belongs to a sibling element, never to this
        // card.
        let Some(opener_end) = find_bytes_from(bytes, card_at + CARD.len(), b">") else {
            continue;
        };
        let Some(block_end) = find_bytes_from(bytes, opener_end + 1, BLOCK_CLOSE) else {
            continue;
        };
        // The engine pairs an anchor with a heading, so anchors scanned
        // before the block's first `<h2` opener can never match its title
        // regex (`<h2[^>]*>.*?<a ...>`). The opener also needs its
        // closing `>`.
        let heading_at = match find_bytes_from(bytes, opener_end + 1, HEADING) {
            Some(at) if at < block_end => at,
            _ => continue,
        };
        let heading_end = match find_bytes_from(bytes, heading_at + HEADING.len(), b">") {
            Some(at) if at < block_end => at,
            _ => continue,
        };
        let mut scan = heading_end + 1;
        while let Some(anchor_at) = find_bytes_from(bytes, scan, ANCHOR) {
            if anchor_at >= block_end {
                break;
            }
            // The engine's title anchor is `<a[^>]*href="X"[^>]*>(T)</a>`:
            // the href must sit in the SAME opening tag as `<a` (no `>`
            // between them), attributes before it included.
            let Some(tag_close) = find_bytes_from(bytes, anchor_at + ANCHOR.len(), b">") else {
                scan = anchor_at + ANCHOR.len();
                continue;
            };
            if tag_close >= block_end {
                scan = anchor_at + ANCHOR.len();
                continue;
            }
            let href_at = match find_bytes_from(bytes, anchor_at + ANCHOR.len(), HREF_KEY) {
                Some(at) if at < tag_close => at + HREF_KEY.len(),
                _ => {
                    scan = anchor_at + ANCHOR.len();
                    continue;
                }
            };
            // The engine's title capture needs a NON-EMPTY href
            // (`([^"]+)`) still inside the card block, AND non-empty anchor
            // text before `</a>` (normalize_text drops an empty title) — a
            // heading-only card or an empty-text anchor parses to zero
            // results.
            let Some(close_quote) = find_bytes_from(bytes, href_at, b"\"") else {
                scan = anchor_at + ANCHOR.len();
                continue;
            };
            let has_href = close_quote > href_at && close_quote < block_end;
            let has_text = match find_bytes_from(bytes, close_quote + 1, b">") {
                Some(tag_end) if tag_end < block_end => {
                    match find_bytes_from(bytes, tag_end + 1, b"</a>") {
                        Some(text_end) if text_end < block_end => bytes[tag_end + 1..text_end]
                            .iter()
                            .any(|byte| !byte.is_ascii_whitespace()),
                        _ => false,
                    }
                }
                _ => false,
            };
            if has_href && has_text {
                return true;
            }
            scan = anchor_at + ANCHOR.len();
        }
    }
    false
}

/// Parser-shaped RSS acceptance (round-20 review P2): an `<item>` block
/// whose `<link>` carries a non-empty trimmed URL — the engine trims before
/// treating the link as present AND before storing it, so a link-less item
/// parses to zero results.
fn rss_feed_has_usable_item(bytes: &[u8]) -> bool {
    const ITEM: &[u8] = b"<item";
    const LINK: &[u8] = b"<link";
    const LINK_CLOSE: &[u8] = b"</link>";
    if !bytes_contain_needle(bytes, BING_RSS_ROOT_NEEDLE) && !bytes_contain_needle(bytes, ITEM) {
        return false;
    }
    const TITLE: &[u8] = b"<title";
    const TITLE_CLOSE: &[u8] = b"</title>";
    let mut cursor = 0;
    while let Some(item_at) = find_bytes_from(bytes, cursor, ITEM) {
        let next_item = find_bytes_from(bytes, item_at + ITEM.len(), ITEM).unwrap_or(bytes.len());
        // The title is MANDATORY (an unmatched title drops the whole item):
        // the prologue-trimmed challenge feed's link-bearing item carries no
        // `<title>` and parses to zero results.
        let mut title_scan = item_at + ITEM.len();
        let mut has_title = false;
        while let Some(title_at) = find_bytes_from(bytes, title_scan, TITLE) {
            if title_at >= next_item {
                break;
            }
            let Some(tag_end) = find_bytes_from(bytes, title_at + TITLE.len(), b">") else {
                break;
            };
            if tag_end >= next_item {
                break;
            }
            let Some(close_at) = find_bytes_from(bytes, tag_end + 1, TITLE_CLOSE) else {
                break;
            };
            if close_at >= next_item {
                break;
            }
            if bytes[tag_end + 1..close_at]
                .iter()
                .any(|byte| !byte.is_ascii_whitespace())
            {
                has_title = true;
                break;
            }
            title_scan = title_at + TITLE.len();
        }
        if !has_title {
            cursor = item_at + ITEM.len();
            continue;
        }
        let mut scan = item_at + ITEM.len();
        while let Some(link_at) = find_bytes_from(bytes, scan, LINK) {
            if link_at >= next_item {
                break;
            }
            // Content starts AFTER the opening tag's `>` — `<link` alone
            // stops at the delimiter, and measuring from there counts the
            // `>` itself as content, blessing an empty `<link></link>`
            // (round-22 review P2: the engine trims the inner URL to empty
            // and drops the item).
            let Some(tag_end) = find_bytes_from(bytes, link_at + LINK.len(), b">") else {
                break;
            };
            if tag_end >= next_item {
                break;
            }
            let content_at = tag_end + 1;
            let Some(close_at) = find_bytes_from(bytes, content_at, LINK_CLOSE) else {
                break;
            };
            if close_at > content_at
                && bytes[content_at..close_at]
                    .iter()
                    .any(|byte| !byte.is_ascii_whitespace())
            {
                return true;
            }
            scan = close_at + LINK_CLOSE.len();
        }
        cursor = item_at + ITEM.len();
    }
    false
}

/// The probe-side counterpart of the engine's `looks_like_bing_rss`
/// (`CodeWhale/crates/tui/src/tools/web/scrape.rs`): whether a body is the
/// Bing `format=rss` channel rather than an HTML SERP or a challenge
/// interstitial — an `<rss` root, or an `<item>`+`<link` pair when the XML
/// prologue was trimmed by an intermediary (HTML pages carry `<link>` for
/// stylesheets but never an `<item>` element). This is the CHALLENGE GATE
/// predicate, not the success needle: the engine consults this sniff before
/// it will even consider a challenge verdict, so a body it accepts parses
/// (likely zero items) and falls through to the HTML channel with its
/// markers unexamined — and so does the probe. The stricter
/// [`body_carries_result_element`] stays the documented ISOMORPHIC
/// APPROXIMATION for the success path.
fn body_looks_like_bing_rss(bytes: &[u8]) -> bool {
    const RSS_LINK: &[u8] = b"<link";
    bytes_contain_needle(bytes, BING_RSS_ROOT_NEEDLE)
        || (bytes_contain_needle(bytes, BING_RSS_ITEM_NEEDLE)
            && bytes_contain_needle(bytes, RSS_LINK))
}

/// The RSS needles shared by [`body_carries_result_element`] and
/// [`body_looks_like_bing_rss`] — defined once so the two predicates cannot
/// drift apart.
const BING_RSS_ROOT_NEEDLE: &[u8] = b"<rss";
const BING_RSS_ITEM_NEEDLE: &[u8] = b"<item>";

/// The shared sliding-window byte needle behind both Bing body checks:
/// exact fragment containment, no case folding at this level (callers
/// pre-fold when a marker set wants it).
fn bytes_contain_needle(haystack: &[u8], needle: &[u8]) -> bool {
    haystack
        .windows(needle.len())
        .any(|window| window == needle)
}

/// The Bing bot-challenge marker check, the probe-side counterpart of the
/// engine's `is_bing_challenge`
/// (`CodeWhale/crates/tui/src/tools/web/scrape.rs`): the same six
/// interstitial markers, ASCII-case-insensitive (the three CJK markers
/// carry no case, so their bytes stay raw and the comparison stays
/// identical to the engine's).
///
/// Like the engine's guard, it is only consulted on a body that produced NO
/// results and that the engine's RSS sniff rejects — the probe calls it
/// after [`body_carries_result_element`] has said "unshaped" and
/// [`body_looks_like_bing_rss`] has said "not the RSS channel" — so a
/// result page that happens to quote one of these words can never fail the
/// probe. Benign challenge-page script asset names the engine deliberately
/// does NOT match (`PoWChallengeSolver`, `sj_cook`) stay non-markers here
/// too.
///
/// One deliberate divergence from the engine's guard, disclosed because the
/// two helpers are documented as counterparts: the engine first strips the
/// raw and percent/HTML-escaped echoes of the USER'S query before matching
/// markers, so a genuine zero-result page echoing a marker-word query is
/// not misread as a challenge. This probe matches the raw body only — safe
/// because its query is the fixed ASCII literal `pinvou`
/// ([`SEARCH_PROBE_QUERY`]), which percent/HTML-encodes to itself, so no
/// echo form can create or hide a marker match. If the probe query ever
/// becomes model-controlled, this helper must grow the engine's echo scrub
/// in the same change.
fn body_carries_challenge_markers(bytes: &[u8]) -> bool {
    const CHALLENGE_MARKERS: &[&[u8]] = &[
        b"captcha",
        b"verify you are human",
        b"unusual traffic",
        "人机验证".as_bytes(),
        "验证码".as_bytes(),
        "请完成验证".as_bytes(),
    ];
    let lowered = bytes.to_ascii_lowercase();
    CHALLENGE_MARKERS
        .iter()
        .any(|marker| bytes_contain_needle(&lowered, marker))
}

/// What [`resolve_search_key`] found for the probed provider.
#[derive(Debug)]
enum ResolvedSearchKey {
    /// A usable key (already trimmed and non-empty).
    Key(String),
    /// No credential reference and no legacy inline key: the key is genuinely
    /// absent, and `no_api_key` is an honest verdict.
    Absent,
    /// The settings file stores a non-empty legacy plaintext `search.api_key`
    /// for this provider (it is the ACTIVE provider, and it accepts keys), but
    /// the credential map has no stored reference yet. A read-only probe can
    /// never run that migration, so it must NOT report the plain `no_api_key`
    /// verdict — the caller surfaces an actionable migration result instead
    /// (round-16 review P2-2).
    LegacyUnmigrated,
}

/// Resolves the key a real search request would sign with, in the order
/// `features/assistant/platform/bridge.rs::search_api_key` uses: the
/// provider's environment variable names first (`env_key_names`), then the
/// credential store entry behind `credentials[provider].credential_ref`.
///
/// `search_api_key` has a THIRD tier the CLI deliberately does not mirror:
/// `self.prefs.search.normalized_api_key()`, the legacy plaintext
/// `search.api_key` field. That field is `#[serde(default, skip_serializing)]`
/// (`platform/prefs/search.rs`), `SearchPrefs::normalize` sets it to `None`
/// on every save, and `UserPrefs::load` ends with
/// `sanitize_plaintext_api_keys()`, which nulls it again — so on any prefs the
/// CLI can load it is unconditionally `None`. Mirroring it would add a tier
/// that can never fire and imply the CLI reads a plaintext key out of
/// settings.json, which it must never do.
///
/// Round-16 review P2-2: the CLI still must DISTINGUISH that legacy state
/// from a truly absent key. A valid unmigrated configuration (the file
/// carries `search.api_key` for the active provider, nothing in
/// `credentials`) is migrated into the credential store by the persisting
/// paths — but this read-only probe skips them, and retrying cannot perform
/// the migration. Reporting `no_api_key` there misdirected the operator
/// toward re-entering a key the app would have migrated for them, so the
/// legacy shape surfaces as [`ResolvedSearchKey::LegacyUnmigrated`] and the
/// caller renders an actionable migration result while the read-only
/// contract (no quarantine, no persist, no store write) stays intact.
fn resolve_search_key<S: CredentialStore>(
    store: &S,
    provider: SearchProvider,
) -> Result<ResolvedSearchKey, String> {
    for name in provider.env_key_names() {
        if let Ok(value) = std::env::var(name) {
            let trimmed = value.trim();
            if !trimmed.is_empty() {
                return Ok(ResolvedSearchKey::Key(trimmed.to_owned()));
            }
        }
    }
    // Read-only probe, so the read must stay read-only: `load()` is the
    // persisting variant (it runs the (idempotent) migrations and can
    // quarantine a corrupt settings.json), while
    // `load_for_validation_with_legacy_search_key()` skips both and only
    // OBSERVES the legacy field. A degraded store refuses here instead of
    // answering `no_api_key` — a key the probe cannot read is not a key the
    // probe knows to be absent, the same honest-miss rule as the reference
    // `get` below.
    let Some((prefs, legacy_search_key_present)) =
        UserPrefs::load_for_validation_with_legacy_search_key()
    else {
        return Err(
            "settings read degraded: the existing settings file could not be read or parsed; the saved search key cannot be resolved (fix or remove settings.json, then retry)"
                .to_string(),
        );
    };
    // The legacy promotion (`promote_legacy_top_level_api_key`) folds the
    // field into the ACTIVE provider's entry — and only into providers that
    // accept a key at all (Bing never gets one). Mirror exactly that shape,
    // so the flag fires only where a real save would migrate a key this
    // provider would actually use.
    let legacy_verdict = || {
        if legacy_search_key_present
            && prefs.search.provider == provider
            && provider.supports_api_key()
        {
            ResolvedSearchKey::LegacyUnmigrated
        } else {
            ResolvedSearchKey::Absent
        }
    };
    // Deliberately NO refresh_credential_states_with_store here: it performs
    // a keychain `get` per configured provider (double keychain I/O on the
    // target, N pointless reads on the others) and this function re-reads
    // the reference's value itself anyway — every refresh outcome yields the
    // identical verdict on the path below (cleared ref -> legacy/absent
    // verdict; kept ref -> the explicit get decides), so the extra round
    // trips bought nothing.
    let Some(credential) = prefs.search.credentials.get(&provider) else {
        return Ok(legacy_verdict());
    };
    let Some(reference) = credential.stored_reference(provider) else {
        return Ok(legacy_verdict());
    };
    // A keychain failure is a credential-store problem, not "no key":
    // swallowing it here would degrade every signed request into a
    // misleading no_api_key report.
    let value = store
        .get(&reference)
        .map_err(|error| error.user_message())?
        .map(|value| value.trim().to_owned())
        .filter(|value| !value.is_empty());
    // Round-50 review: the same honest-miss rule the model lanes apply via
    // `resolve_saved_model_key_honest` — under the file-fallback valves a
    // `get` miss cannot distinguish "never stored" from "stored in an OS
    // keyring this process cannot reach", and reporting the false
    // `no_api_key` verdict here would hand a script a state it might act on
    // (this lane's own suggested repair, `settings search set`, overwrites
    // the same deterministic reference). The caller maps this error to the
    // `credential_unavailable` probe row like every other lane.
    // A VERIFIED-absent stored value (store reachable, reference resolves to
    // nothing usable) falls through to the same legacy/absent verdict as a
    // missing reference: the legacy promotion overwrites the empty entry on
    // the persisting paths, so the migration result stays the honest one.
    match honest_reference_get(store, &reference, value, || {
        format!(
            "the OS keyring holding the {} search key is unreachable from this process; the stored key cannot be verified here",
            provider.as_str()
        )
    })? {
        Some(key) => Ok(ResolvedSearchKey::Key(key)),
        None => Ok(legacy_verdict()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use pinvou3_lib::platform::credential_store::CredentialError;

    // The credential-lane tests all steer the product through the
    // process-wide environment (`PINVOU3_HOME`, the `--api-key-env`
    // variable), so they run one at a time under this lock — the same rule
    // the integration suites' `ENV_LOCK` enforces. Each test takes the lock
    // itself and declares the guard BEFORE its `TempHome`/`TempEnv` guards,
    // so the fixture restores the environment while the lock is still held.
    //
    // This is the lib test binary's SHARED env lock (the gaia test in
    // `lib.rs` holds the same one through its `TempHome` guard), not a
    // models-local static: a per-module lock would serialize inside this
    // module and still race the gaia fixture's `PINVOU3_HOME` swaps.
    use crate::support::{ENV_LOCK, test_support::TempHome};

    /// Round-36 review (zhuowp P2, round four): configuring a fresh
    /// install's synthesized stock row CONVERTS it — the stock id "default"
    /// is preserved (session bindings and vision references to it stay
    /// valid) and the active pointer carries forward to the converted id
    /// instead of silently falling to an unrelated earlier model.
    #[test]
    fn add_onto_the_synthesized_stock_row_preserves_its_id_and_active() {
        let _env_lock = ENV_LOCK.lock().unwrap_or_else(|p| p.into_inner());
        let _home = TempHome::new("add-stock-conversion");
        let _key = TempEnv::set("MODELS_UNIT_TEST_KEY", "sk-stock-conversion");
        let store = RecordingStore::new();

        // A first load synthesizes the stock row (active) and an unrelated
        // earlier model is added — the pre-condition for the silent fallback
        // the review describes (the old flow dropped active to None and the
        // resolution fell through to the earlier model).
        let preset = ModelPreset::default();
        UserPrefs::load();
        let earlier = add_model(
            &store,
            "Earlier",
            "earlier-model",
            "http://127.0.0.1:9/v1",
            None,
        );
        assert_ne!(earlier, "default");
        assert_eq!(
            UserPrefs::load().advanced.active_model_id.as_deref(),
            Some("default"),
            "fixture: the synthesized stock row starts active"
        );

        // The Add resolves onto the stock identity (platform default model +
        // default endpoint): it must land ON the stock id, not a fresh one.
        let outcome = add(
            &store,
            AddModel {
                preset,
                name: "Stock conversion".to_owned(),
                model: preset.default_model().to_owned(),
                base_url: preset.default_base_url().to_owned(),
                api_key_env: Some("MODELS_UNIT_TEST_KEY".to_owned()),
                api_key_stdin: false,
                context_window: None,
                max_output: None,
                reasoning_effort: None,
                metadata: ModelMetadata::default(),
                set_active: false,
            },
            OutputMode::Human,
        )
        .expect("add succeeds");
        assert_eq!(
            outcome.stdout.trim(),
            "id: default",
            "the conversion must preserve the stock id: {}",
            outcome.stdout
        );
        let prefs = UserPrefs::load();
        assert!(
            prefs
                .model_by_id("default")
                .expect("the stock id still exists")
                .credential_ref
                .is_some(),
            "the converted record carries the requested configuration"
        );
        assert!(
            !prefs
                .model_by_id("default")
                .expect("stock row")
                .first_run_synthesized,
            "the converted row is user-owned"
        );
        assert_eq!(
            prefs.advanced.active_model_id.as_deref(),
            Some("default"),
            "active carries forward to the converted stock id (was the stock row) instead of silently falling to the earlier model"
        );
    }

    #[test]
    fn transport_error_scrubs_url_userinfo_before_the_report() {
        // Round-44 review pin: reqwest's Display embeds the full URL,
        // userinfo included, and the scrubber must run before the probe
        // report is built. A free-form stored base_url with userinfo that
        // fails on the transport layer would otherwise echo `user:pass`
        // into the report (and, on the scheduled/memory organize lanes,
        // into the durable error strings). Port 1 is refused locally, so
        // the test stays hermetic; the timeout bounds any platform whose
        // refusal is slower.
        let error = reqwest::blocking::Client::builder()
            .timeout(std::time::Duration::from_secs(2))
            .build()
            .expect("client")
            .get("http://user:pass@127.0.0.1:1/v1")
            .send()
            .expect_err("connecting to port 1 must fail");
        let probe = connection_error_result(&error);
        let detail = probe.detail.unwrap_or_default();
        assert!(
            !detail.contains("user:pass"),
            "the transport detail must not carry the userinfo: {detail}"
        );
    }

    #[test]
    fn non_json_2xx_body_fails_the_search_probe_for_json_convention_providers() {
        // Round-36 review minor: a captive portal or an HTML interstitial
        // served with 200 used to parse as "no business error" and pass the
        // probe; for the three providers with declared JSON conventions it
        // must fail as response_unreadable, while Tavily (no error-code
        // convention) stays unjudged.
        let portal = "<html>please log in to the wifi</html>";
        for provider in [
            SearchProvider::Metaso,
            SearchProvider::Bocha,
            SearchProvider::Baidu,
        ] {
            let (code, _) = search_body_error(provider, portal)
                .unwrap_or_else(|| panic!("{provider:?}: a non-JSON body must fail the probe"));
            assert_eq!(code, "response_unreadable");
        }
        assert!(search_body_error(SearchProvider::Tavily, portal).is_none());
        // A well-formed envelope still classifies by its business code.
        assert!(search_body_error(SearchProvider::Metaso, r#"{"code":0}"#).is_none());
    }

    /// The bing shape needle is pinned at its real length: the historical
    /// `windows(17)` against the 18-byte `<li class="b_algo"` marker made
    /// the comparison constant-false, so every genuine result page was
    /// reported as `http_error` with exit 1. The non-ignored unit test keeps
    /// the live-lane check honest (the endpoint test itself stays
    /// `#[ignore]` — no network in CI). Round-20/23 review P2: acceptance is
    /// parser-shaped now, so the needle is necessary but not sufficient — a
    /// real result page carries the heading-anchored card the pinned parser
    /// consumes, while marker-only fragments (a bare card, a heading-only
    /// card) stay unshaped exactly like the zero-result parses they are.
    #[test]
    fn bing_shape_check_matches_a_real_result_page() {
        let page = b"<html><body><ul><li class=\"b_algo\"><h2>\
                     <a href=\"https://example.com\">Result</a></h2></li></ul></body></html>";
        assert!(body_carries_result_element(page));
        // Attribute-bearing variants share the leading fragment; the anchor
        // carries the href needle the parser needs.
        assert!(body_carries_result_element(
            b"<li class=\"b_algo h-4\"><h2>\
              <a href=\"https://example.com\">R</a></h2></li>"
        ));
        // Round-25 review P2: ordinary attributes BEFORE the href are
        // engine-valid (`<a[^>]*href=...>`); the anchor needle must find the
        // href inside the same opening tag instead of demanding the literal
        // `<a href="` prefix.
        assert!(body_carries_result_element(
            b"<li class=\"b_algo\"><h2>\
              <a class=\"title\" href=\"https://example.com\">R</a></h2></li>"
        ));
        // Consent/captcha pages (2xx, no result element) stay unshaped, as
        // do hostile near-misses.
        assert!(!body_carries_result_element(
            b"<html>please accept cookies</html>"
        ));
        assert!(!body_carries_result_element(b"<li class=\"b_alg\">"));
        assert!(!body_carries_result_element(b""));
        // Marker-only shapes the needle HITS but the pinned parser reduces
        // to zero results: a bare card fragment (the needle-sized boundary
        // the old windows(17) missed — still hit by the needle itself, which
        // is what keeps the anchored page above honest) and the old
        // heading-only fixture.
        assert!(!body_carries_result_element(b"<li class=\"b_algo\""));
        assert!(!body_carries_result_element(b"<li class=\"b_algo"));
        assert!(!body_carries_result_element(
            b"<html><body><ul><li class=\"b_algo\"><h2>Result</h2></li></ul></body></html>"
        ));
    }

    /// The RSS channel (the engine lane's preferred `format=rss` answer)
    /// passes the same shape check: a minimal RSS 2.0 body with one `<item>`
    /// is result-shaped. An `<rss` root with NO `<item>` — the empty-channel
    /// answer the engine falls back from — and an `<item>` without an
    /// `<rss` root both stay unshaped HERE: the success needle is the
    /// stricter ISOMORPHIC APPROXIMATION on purpose.
    ///
    /// The challenge gate must NOT reuse that needle: the engine's
    /// `looks_like_bing_rss` sniff accepts an `<rss` root OR an
    /// `<item>`+`<link` pair (the prologue-trimmed feed), and a body the
    /// sniff accepts never reaches the challenge check — it parses (likely
    /// zero items) and falls through to the HTML channel.
    /// [`body_looks_like_bing_rss`] pins that predicate: the `<link` half in
    /// particular is what the old gate (keyed on the success needle) forgot.
    #[test]
    fn bing_shape_check_accepts_the_rss_lane() {
        let rss = b"<rss version=\"2.0\"><channel><item><title>t</title>\
                    <link>https://example.com</link></item></channel></rss>";
        assert!(body_carries_result_element(rss));
        // `<rss` envelope, zero items: empty channel, not a result set.
        assert!(!body_carries_result_element(
            b"<rss version=\"2.0\"><channel></channel></rss>"
        ));
        // An `<item>` fragment without an `<rss` root is not the RSS lane.
        assert!(!body_carries_result_element(b"<html><item>x</item></html>"));
        // The ENGINE sniff, by contrast: a prologue-less `<item>`+`<link`
        // body is RSS-shaped — it must fall through to the HTML channel,
        // never short-circuit on a marker — while the same body missing the
        // `<link` half stays unshaped to the sniff too, and an `<rss` root
        // alone is already shaped regardless of items.
        assert!(body_looks_like_bing_rss(
            b"<html><item><link>https://example.com/r</link></item></html>"
        ));
        assert!(!body_looks_like_bing_rss(b"<html><item>x</item></html>"));
        assert!(body_looks_like_bing_rss(
            b"<rss version=\"2.0\"><channel></channel></rss>"
        ));
    }

    /// Review canary for the hand-sync obligation documented on
    /// [`BING_SEARCH_ENDPOINT`] and [`BING_PROBE_USER_AGENT`]: the literals
    /// below are copies of the engine lane's `BING_ENDPOINT`
    /// (`CodeWhale/crates/tui/src/tools/web_search.rs`) and
    /// `BROWSER_USER_AGENT` (`CodeWhale/crates/tui/src/tools/web/scrape.rs`).
    /// If either side drifts, the probe stops driving the request
    /// `run_bing_search` drives — bing.com may then serve the probe a
    /// different page than the search lane gets — so the engine lane and
    /// this pin must change in the same commit.
    #[test]
    fn bing_probe_lane_literals_hand_sync_with_the_engine() {
        assert_eq!(BING_SEARCH_ENDPOINT, "https://www.bing.com/search");
        assert_eq!(
            BING_PROBE_USER_AGENT,
            "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/17.0 Safari/605.1.15"
        );
        assert_eq!(
            BING_PROBE_ACCEPT,
            "text/html,application/xhtml+xml,application/xml;q=0.9,*/*;q=0.8"
        );
        // The resolved `scrape_accept_language(None)` default market
        // (web_search.rs pins the same literal in its own test).
        assert_eq!(BING_PROBE_ACCEPT_LANGUAGE, "en-US,en;q=0.9");
    }

    /// The challenge marker check carries the same six interstitial markers
    /// as the engine's `is_bing_challenge`, ASCII-case-insensitive. Real
    /// answer pages never match: result HTML, an empty RSS feed, and the
    /// benign challenge-page script asset names the engine deliberately does
    /// NOT classify as markers (`PoWChallengeSolver`, `sj_cook`).
    #[test]
    fn bing_challenge_marker_check_matches_the_engine_interstitial_markers() {
        assert!(body_carries_challenge_markers(
            b"<html>Solve the CAPTCHA to continue</html>"
        ));
        assert!(body_carries_challenge_markers(
            b"Please Verify You Are Human to continue"
        ));
        assert!(body_carries_challenge_markers(
            b"our systems have detected unusual traffic"
        ));
        assert!(body_carries_challenge_markers("请完成人机验证".as_bytes()));
        assert!(body_carries_challenge_markers("输入验证码".as_bytes()));
        assert!(body_carries_challenge_markers(
            "请完成验证以继续".as_bytes()
        ));
        assert!(!body_carries_challenge_markers(
            b"<rss version=\"2.0\"><channel></channel></rss>"
        ));
        assert!(!body_carries_challenge_markers(
            b"<html><body><ul><li class=\"b_algo\"><h2>Result</h2></li></ul></body></html>"
        ));
        assert!(!body_carries_challenge_markers(
            b"PoWChallengeSolver(); sj_cook = {};"
        ));
        assert!(!body_carries_challenge_markers(b""));
    }

    /// Bodies the dual-channel loopback tests below serve. They are the two
    /// channels' answers in miniature: a one-item RSS feed (the engine lane's
    /// success shape), an empty RSS feed (the empty-channel answer the engine
    /// falls back from), the HTML SERP result shape, and a challenge
    /// interstitial carrying engine markers but no result element.
    const BING_TEST_RSS_RESULT: &str = "<rss version=\"2.0\"><channel><item>\
         <title>t</title><link>https://example.com</link></item></channel></rss>";
    const BING_TEST_EMPTY_RSS: &str = "<rss version=\"2.0\"><channel></channel></rss>";
    // Round-20 review P2: the positive SERP fixture carries the shape the
    // pinned parser actually ACCEPTS (an `<h2>` with an anchored, non-empty
    // href); the old heading-only shape parses to zero results and is kept
    // as its own body for the unsuccessful path.
    const BING_TEST_HTML_RESULT: &str = "<html><body><ul><li class=\"b_algo\"><h2>\
         <a href=\"https://example.com\">Result</a></h2></li></ul></body></html>";
    const BING_TEST_HTML_HEADLESS: &str =
        "<html><body><ul><li class=\"b_algo\"><h2>Result</h2></li></ul></body></html>";
    // An RSS item with a title but no link: the engine's RSS parser drops it
    // (a link is mandatory), so the probe must not bless the feed either.
    const BING_TEST_RSS_LINKLESS: &str =
        "<rss version=\"2.0\"><channel><item><title>t</title></item></channel></rss>";
    const BING_TEST_CHALLENGE_HTML: &str = "<html><body>Our systems have detected \
         unusual traffic; please verify you are human.</body></html>";

    /// Channel 1 answers with a result-shaped RSS feed: the probe passes on
    /// the RSS lane alone and never sends the HTML fallback — one request,
    /// the engine lane's happy path. The query-bearing route only matches
    /// targets carrying `format=rss`, so a hit there proves request 1 went
    /// out on the RSS channel, and zero hits on the bare path proves no
    /// fallback.
    #[test]
    fn bing_probe_rss_channel_result_passes_without_the_html_fallback() {
        let client = reqwest::blocking::Client::builder()
            .build()
            .expect("client builds");
        let mock = spawn_probe_mock(&[
            ("/search?format=rss", 200, BING_TEST_RSS_RESULT),
            ("/search", 200, BING_TEST_HTML_RESULT),
        ]);
        // The endpoint carries the same path shape as the pinned production
        // literal (`https://www.bing.com/search`), so the mock's routes key
        // on `/search` exactly like the real lane.
        let endpoint = format!("{}/search", mock.base_url);
        let probe = run_bing_probe_at(&client, &endpoint);
        assert!(
            probe.ok,
            "a shaped RSS answer must pass (code {:?}, detail {:?})",
            probe.code, probe.detail
        );
        assert_eq!(probe.code, "ok");
        assert_eq!(probe.detail.as_deref(), Some("HTTP 200"));
        assert_eq!(probe.verified, VERIFIED_LIVE_PROBE);
        assert_eq!(mock.hits_for("/search?format=rss"), 1);
        assert_eq!(
            mock.hits_for("/search"),
            0,
            "no HTML fallback after a shaped RSS answer"
        );
        assert_eq!(
            mock.ua_for("/search?format=rss").as_deref(),
            Some(BING_PROBE_USER_AGENT),
            "the RSS request must carry the engine's pinned fingerprint"
        );
    }

    /// Round-20 review P2, the UNUSUAL path: a body that carries the
    /// result MARKERS but no result the pinned parser ACCEPTS (a
    /// heading-only b_algo card, a link-less RSS item) must not report
    /// `ok` — the marker-level verdict blessed shapes the engine parses to
    /// zero results and let the probe skip the fallback the engine takes.
    /// Both probes run to their final channel (channel 2's plain SERP
    /// answer, also marker-only) and fail as `http_error`, exactly like the
    /// engine answering "no results".
    #[test]
    fn bing_probe_marker_only_bodies_fail_instead_of_passing() {
        let client = reqwest::blocking::Client::builder()
            .build()
            .expect("client builds");
        // Channel 1 answers with the heading-only card; the probe must fall
        // through to channel 2 (whose answer is marker-only too) and fail —
        // the engine takes the same fallback (zero accepted results).
        let mock = spawn_probe_mock(&[
            ("/search?format=rss", 200, BING_TEST_HTML_HEADLESS),
            ("/search", 200, BING_TEST_HTML_HEADLESS),
        ]);
        let endpoint = format!("{}/search", mock.base_url);
        let probe = run_bing_probe_at(&client, &endpoint);
        assert!(
            !probe.ok,
            "a heading-only b_algo card is not a usable result (code {:?}, detail {:?})",
            probe.code, probe.detail
        );
        assert_eq!(probe.code, "http_error");
        assert_eq!(mock.hits_for("/search?format=rss"), 1);
        // The engine CARRIES an HTML-SERP-shaped channel-1 body into
        // channel-2 semantics (html_body = Some(body), no refetch — only a
        // BLANK body is dropped), so the carry-classified answer fires
        // without a second request.
        assert_eq!(
            mock.hits_for("/search"),
            0,
            "the carried body classifies without a refetch"
        );

        // The RSS shortcut has the same mismatch: an item without a usable
        // link parses to zero results, so the probe must fall through too.
        let mock = spawn_probe_mock(&[
            ("/search?format=rss", 200, BING_TEST_RSS_LINKLESS),
            ("/search", 200, BING_TEST_HTML_HEADLESS),
        ]);
        let endpoint = format!("{}/search", mock.base_url);
        let probe = run_bing_probe_at(&client, &endpoint);
        assert!(
            !probe.ok,
            "a link-less RSS item is not a usable result (code {:?}, detail {:?})",
            probe.code, probe.detail
        );
        assert_eq!(probe.code, "http_error");
        assert_eq!(mock.hits_for("/search"), 1, "the engine's fallback fires");

        // Round-22 review P2 negative controls: an EMPTY link and a
        // whitespace-only link both trim to zero — neither may bless the
        // feed (the opening-tag delimiter must not count as content).
        for feed in [
            "<rss version=\"2.0\"><channel><item><title>ok</title><link></link>\
             </item></channel></rss>",
            "<rss version=\"2.0\"><channel><item><title>ok</title><link>   </link>\
             </item></channel></rss>",
        ] {
            let mock = spawn_probe_mock(&[
                ("/search?format=rss", 200, feed),
                ("/search", 200, BING_TEST_HTML_HEADLESS),
            ]);
            let endpoint = format!("{}/search", mock.base_url);
            let probe = run_bing_probe_at(&client, &endpoint);
            assert!(
                !probe.ok,
                "an empty/whitespace link must not bless the feed ({feed:?}; code {:?}, detail {:?})",
                probe.code, probe.detail
            );
            assert_eq!(probe.code, "http_error");
            assert_eq!(mock.hits_for("/search"), 1, "the engine's fallback fires");
        }

        // Round-23 review P2 negative controls: the heading CONTEXT is
        // mandatory. The pinned engine's title regex pairs the anchor with
        // an `<h2>` opener (`<h2[^>]*>.*?<a ...>`), so an anchor in a `<p>`
        // (no heading anywhere) and an anchor placed BEFORE the card's only
        // heading both parse to zero results — neither may bless the card.
        // Round-24 review P2: the engine's result regex captures the card
        // block only through the FIRST `</li>`, so a heading and an anchor
        // the block close splits apart are a zero-result parse too — the
        // outside-card anchor must not be found by extending the scan past
        // the card.
        for page in [
            "<html><body><ul><li class=\"b_algo\"><p>\
             <a href=\"https://example.com\">Result</a></p></li></ul></body></html>",
            "<html><body><ul><li class=\"b_algo\">\
             <a href=\"https://example.com\">Result</a><h2>Result</h2>\
             </li></ul></body></html>",
            "<li class=\"b_algo\"><h2>Heading</h2></li>\
             <p><a href=\"https://example.com\">Result</a></p>",
        ] {
            let mock =
                spawn_probe_mock(&[("/search?format=rss", 200, page), ("/search", 200, page)]);
            let endpoint = format!("{}/search", mock.base_url);
            let probe = run_bing_probe_at(&client, &endpoint);
            assert!(
                !probe.ok,
                "an anchor outside a heading must not bless the card ({page:?}; \
                 code {:?}, detail {:?})",
                probe.code, probe.detail
            );
            assert_eq!(probe.code, "http_error");
            assert_eq!(mock.hits_for("/search?format=rss"), 1);
            assert_eq!(
                mock.hits_for("/search"),
                0,
                "the carried body classifies without a refetch"
            );
        }
    }

    /// Round-20 review P2, the ORDINARY path with the same fixtures: the
    /// anchored SERP card passes, and a link-bearing RSS item passes — the
    /// parser acceptance upgrade must not turn genuinely usable bodies red.
    #[test]
    fn bing_probe_anchored_serp_and_linked_rss_still_pass() {
        let client = reqwest::blocking::Client::builder()
            .build()
            .expect("client builds");
        let mock = spawn_probe_mock(&[
            ("/search?format=rss", 200, BING_TEST_RSS_RESULT),
            ("/search", 200, BING_TEST_HTML_RESULT),
        ]);
        let endpoint = format!("{}/search", mock.base_url);
        let probe = run_bing_probe_at(&client, &endpoint);
        assert!(probe.ok, "a linked RSS item must pass ({:?})", probe.detail);
        assert_eq!(probe.code, "ok");
        let mock = spawn_probe_mock(&[
            ("/search?format=rss", 200, BING_TEST_EMPTY_RSS),
            ("/search", 200, BING_TEST_HTML_RESULT),
        ]);
        let endpoint = format!("{}/search", mock.base_url);
        let probe = run_bing_probe_at(&client, &endpoint);
        assert!(
            probe.ok,
            "an anchored SERP card must pass on the HTML lane ({:?})",
            probe.detail
        );
        assert_eq!(probe.code, "ok");

        // Round-25 review P2: ordinary attributes before the href are
        // engine-valid (`<a[^>]*href=...>`) — an attr-bearing anchor must
        // pass the probe on its own (the old literal needle reported the
        // healthy lane as http_error).
        let attr_anchor_page = "<html><body><ul><li class=\"b_algo\"><h2>\
             <a class=\"title\" href=\"https://example.test/result\">Example</a>\
             </h2></li></ul></body></html>";
        let mock = spawn_probe_mock(&[
            ("/search?format=rss", 200, attr_anchor_page),
            ("/search", 200, BING_TEST_HTML_HEADLESS),
        ]);
        let endpoint = format!("{}/search", mock.base_url);
        let probe = run_bing_probe_at(&client, &endpoint);
        assert!(
            probe.ok,
            "an attribute-bearing result anchor must pass ({:?}, detail {:?})",
            probe.code, probe.detail
        );
        assert_eq!(probe.code, "ok");
        assert_eq!(
            mock.hits_for("/search"),
            0,
            "no fallback after an attr-anchor result"
        );
    }

    /// The engine's short-circuit, mirrored: an RSS-channel answer with NO
    /// results that carries a challenge marker fails as `challenge_page`
    /// immediately — the HTML fallback route stays untouched, because the
    /// engine reports the challenge instead of re-probing with the same
    /// blocked fingerprint. This is the edge where the old single-request
    /// HTML probe inverted the verdict (probe green, engine red).
    #[test]
    fn bing_probe_challenge_on_the_rss_channel_short_circuits_before_the_html_fallback() {
        let client = reqwest::blocking::Client::builder()
            .build()
            .expect("client builds");
        let mock = spawn_probe_mock(&[
            ("/search?format=rss", 200, BING_TEST_CHALLENGE_HTML),
            ("/search", 200, BING_TEST_HTML_RESULT),
        ]);
        // The endpoint carries the same path shape as the pinned production
        // literal (`https://www.bing.com/search`), so the mock's routes key
        // on `/search` exactly like the real lane.
        let endpoint = format!("{}/search", mock.base_url);
        let probe = run_bing_probe_at(&client, &endpoint);
        assert!(
            !probe.ok,
            "a challenge page must fail the probe (code {:?}, detail {:?})",
            probe.code, probe.detail
        );
        assert_eq!(probe.code, "challenge_page");
        assert!(
            probe
                .detail
                .as_deref()
                .is_some_and(|detail| detail.contains("challenge")),
            "the detail must name the challenge (detail {:?})",
            probe.detail
        );
        assert_eq!(probe.verified, VERIFIED_LIVE_PROBE);
        assert_eq!(mock.hits_for("/search?format=rss"), 1);
        assert_eq!(
            mock.hits_for("/search"),
            0,
            "the challenge short-circuits before the HTML fallback"
        );
    }

    /// The engine classifies a 2xx HTML-channel body that parses to zero
    /// results AND carries interstitial markers as a bot challenge, so the
    /// probe's channel 2 must report `challenge_page` — not the generic
    /// `http_error` that misdirects the user away from the egress remedy.
    /// Channel 1 here answers non-2xx (the transport-degraded shape), so
    /// the fallback runs and its challenge verdict is the final row.
    #[test]
    fn bing_probe_challenge_on_the_html_channel_is_diagnosed_not_generic() {
        let client = reqwest::blocking::Client::builder()
            .build()
            .expect("client builds");
        let mock = spawn_probe_mock(&[
            ("/search?format=rss", 503, ""),
            ("/search", 200, BING_TEST_CHALLENGE_HTML),
        ]);
        // The endpoint carries the same path shape as the pinned production
        // literal (`https://www.bing.com/search`), so the mock's routes key
        // on `/search` exactly like the real lane.
        let endpoint = format!("{}/search", mock.base_url);
        let probe = run_bing_probe_at(&client, &endpoint);
        assert!(
            !probe.ok,
            "a channel-2 challenge page must fail the probe (code {:?}, detail {:?})",
            probe.code, probe.detail
        );
        assert_eq!(
            probe.code, "challenge_page",
            "a marker-carrying result-less HTML answer is a challenge, not http_error"
        );
        assert!(
            probe
                .detail
                .as_deref()
                .is_some_and(|detail| detail.contains("challenge")),
            "the detail must name the challenge (detail {:?})",
            probe.detail
        );
        assert_eq!(probe.verified, VERIFIED_LIVE_PROBE);
        assert_eq!(mock.hits_for("/search?format=rss"), 1);
        assert_eq!(mock.hits_for("/search"), 1);
    }

    /// The engine never judges a challenge on a body its RSS sniff accepts,
    /// and the probe must not either. A prologue-less `<item>`+`<link` body
    /// (an intermediary trimmed the XML prologue) is RSS-shaped to
    /// `looks_like_bing_rss` even though it fails the probe's stricter
    /// success needle — so a marker in it does NOT short-circuit: the
    /// probe falls through to the HTML channel like the engine, which
    /// parses the feed (zero items) and moves on. The old gate keyed on
    /// the success needle short-circuited this exact body.
    #[test]
    fn bing_probe_item_link_body_without_a_prologue_falls_through_like_the_engine() {
        let client = reqwest::blocking::Client::builder()
            .build()
            .expect("client builds");
        let trimmed_feed = "<html><item><link>https://example.com/r</link>\
             our systems have detected unusual traffic</item></html>";
        let mock = spawn_probe_mock(&[
            ("/search?format=rss", 200, trimmed_feed),
            ("/search", 200, BING_TEST_HTML_RESULT),
        ]);
        // The endpoint carries the same path shape as the pinned production
        // literal (`https://www.bing.com/search`), so the mock's routes key
        // on `/search` exactly like the real lane.
        let endpoint = format!("{}/search", mock.base_url);
        let probe = run_bing_probe_at(&client, &endpoint);
        assert!(
            probe.ok,
            "a sniff-shaped body must fall through like the engine (code {:?}, detail {:?})",
            probe.code, probe.detail
        );
        assert_eq!(probe.code, "ok");
        assert_eq!(mock.hits_for("/search?format=rss"), 1);
        assert_eq!(
            mock.hits_for("/search"),
            1,
            "an `<item>`+`<link` body never short-circuits: the engine sniffs it as RSS"
        );
    }

    /// Same alignment, `<rss`-rooted case: an `<rss` envelope with zero
    /// items is the empty-channel answer the engine falls back from —
    /// markers in it are unexamined (`looks_like_bing_rss` accepts the
    /// root alone) — so the probe falls through to a working HTML lane
    /// instead of reporting the challenge the engine would never report.
    #[test]
    fn bing_probe_rss_rooted_challenge_body_falls_through_like_the_engine() {
        let client = reqwest::blocking::Client::builder()
            .build()
            .expect("client builds");
        let empty_rss_with_marker = "<rss version=\"2.0\"><channel>\
             <description>unusual traffic from your network</description>\
             </channel></rss>";
        let mock = spawn_probe_mock(&[
            ("/search?format=rss", 200, empty_rss_with_marker),
            ("/search", 200, BING_TEST_HTML_RESULT),
        ]);
        // The endpoint carries the same path shape as the pinned production
        // literal (`https://www.bing.com/search`), so the mock's routes key
        // on `/search` exactly like the real lane.
        let endpoint = format!("{}/search", mock.base_url);
        let probe = run_bing_probe_at(&client, &endpoint);
        assert!(
            probe.ok,
            "an `<rss`-rooted body must fall through like the engine (code {:?}, detail {:?})",
            probe.code, probe.detail
        );
        assert_eq!(probe.code, "ok");
        assert_eq!(mock.hits_for("/search?format=rss"), 1);
        assert_eq!(
            mock.hits_for("/search"),
            1,
            "the sniff accepts an `<rss` root alone: markers stay unexamined"
        );
    }

    /// The mainland-collapse edge that motivated the dual channel: the RSS
    /// channel answers VALID but EMPTY (no items), while the HTML lane works.
    /// The engine falls back and finds results, so the probe must too — the
    /// old bare-HTML probe reported red on exactly this engine-green state.
    #[test]
    fn bing_probe_empty_rss_channel_falls_back_to_a_working_html_lane() {
        let client = reqwest::blocking::Client::builder()
            .build()
            .expect("client builds");
        let mock = spawn_probe_mock(&[
            ("/search?format=rss", 200, BING_TEST_EMPTY_RSS),
            ("/search", 200, BING_TEST_HTML_RESULT),
        ]);
        // The endpoint carries the same path shape as the pinned production
        // literal (`https://www.bing.com/search`), so the mock's routes key
        // on `/search` exactly like the real lane.
        let endpoint = format!("{}/search", mock.base_url);
        let probe = run_bing_probe_at(&client, &endpoint);
        assert!(
            probe.ok,
            "the HTML fallback must rescue an empty RSS feed (code {:?}, detail {:?})",
            probe.code, probe.detail
        );
        assert_eq!(probe.code, "ok");
        assert_eq!(mock.hits_for("/search?format=rss"), 1);
        assert_eq!(mock.hits_for("/search"), 1);
        assert_eq!(
            mock.ua_for("/search").as_deref(),
            Some(BING_PROBE_USER_AGENT),
            "the fallback request must carry the same fingerprint"
        );
    }

    /// A truly blank 2xx channel-1 body (no rss envelope at all) is dropped
    /// exactly like the engine's carry gate drops it, and the probe falls
    /// through to the HTML refetch — the blank body must not be carried
    /// into a silent `http_error` verdict.
    #[test]
    fn bing_probe_blank_rss_body_falls_through_to_the_html_refetch() {
        let client = reqwest::blocking::Client::builder()
            .build()
            .expect("client builds");
        let mock = spawn_probe_mock(&[
            ("/search?format=rss", 200, ""),
            ("/search", 200, BING_TEST_HTML_RESULT),
        ]);
        let endpoint = format!("{}/search", mock.base_url);
        let probe = run_bing_probe_at(&client, &endpoint);
        assert!(
            probe.ok,
            "the blank body must fall through to the working HTML lane (code {:?}, detail {:?})",
            probe.code, probe.detail
        );
        assert_eq!(probe.code, "ok");
        assert_eq!(mock.hits_for("/search?format=rss"), 1);
        assert_eq!(
            mock.hits_for("/search"),
            1,
            "the blank body must be refetched, not carried"
        );
    }

    /// A non-2xx RSS answer falls through to the HTML channel without
    /// failing — the engine treats RSS as an optimization, not a requirement.
    /// (The transport-error arm shares this `if let Ok` guard; it cannot be
    /// pointed at one loopback host without killing both channels.)
    #[test]
    fn bing_probe_non_2xx_rss_channel_falls_back_to_the_html_lane() {
        let client = reqwest::blocking::Client::builder()
            .build()
            .expect("client builds");
        let mock = spawn_probe_mock(&[
            ("/search?format=rss", 503, "busy"),
            ("/search", 200, BING_TEST_HTML_RESULT),
        ]);
        // The endpoint carries the same path shape as the pinned production
        // literal (`https://www.bing.com/search`), so the mock's routes key
        // on `/search` exactly like the real lane.
        let endpoint = format!("{}/search", mock.base_url);
        let probe = run_bing_probe_at(&client, &endpoint);
        assert!(
            probe.ok,
            "the HTML lane decides, not the RSS status (code {:?}, detail {:?})",
            probe.code, probe.detail
        );
        assert_eq!(probe.code, "ok");
        assert_eq!(probe.detail.as_deref(), Some("HTTP 200"));
        assert_eq!(mock.hits_for("/search?format=rss"), 1);
        assert_eq!(mock.hits_for("/search"), 1);
    }

    /// Both channels carry the engine's full request fingerprint. The
    /// engine's `bing_get` sends `Accept` and `Accept-Language` on every
    /// Bing request (its client adds the UA at build time), and the probe
    /// sends its UA per-request — so all three headers must reach the wire
    /// on BOTH probe channels with the engine's exact literals, or bing.com
    /// can serve the probe a different page than the search lane gets. The
    /// empty-RSS answer on channel 1 forces the fallback, so both channels
    /// fire and both get asserted.
    #[test]
    fn bing_probe_carries_the_engine_headers_on_both_channels() {
        let client = reqwest::blocking::Client::builder()
            .build()
            .expect("client builds");
        let mock = spawn_probe_mock(&[
            ("/search?format=rss", 200, BING_TEST_EMPTY_RSS),
            ("/search", 200, BING_TEST_HTML_RESULT),
        ]);
        // The endpoint carries the same path shape as the pinned production
        // literal (`https://www.bing.com/search`), so the mock's routes key
        // on `/search` exactly like the real lane.
        let endpoint = format!("{}/search", mock.base_url);
        let probe = run_bing_probe_at(&client, &endpoint);
        assert!(
            probe.ok,
            "the fixture must drive both channels (code {:?}, detail {:?})",
            probe.code, probe.detail
        );
        assert_eq!(mock.hits_for("/search?format=rss"), 1);
        assert_eq!(mock.hits_for("/search"), 1);
        for route in ["/search?format=rss", "/search"] {
            assert_eq!(
                mock.header_for(route, "accept").as_deref(),
                Some(BING_PROBE_ACCEPT),
                "the {route} request must carry the engine's Accept literal"
            );
            assert_eq!(
                mock.header_for(route, "accept-language").as_deref(),
                Some(BING_PROBE_ACCEPT_LANGUAGE),
                "the {route} request must carry the engine's resolved default-market Accept-Language"
            );
            assert_eq!(
                mock.ua_for(route).as_deref(),
                Some(BING_PROBE_USER_AGENT),
                "the {route} request must carry the engine's pinned fingerprint"
            );
        }
    }

    /// A clean resultless non-RSS body (no challenge markers) is judged by
    /// the carried-body path and does NOT re-request the bare endpoint —
    /// the engine carries it into channel-2 semantics too, so the probe's
    /// `http_error` verdict is the engine's verdict, at one request.
    #[test]
    fn bing_probe_carries_a_clean_resultless_body_without_a_refetch() {
        let client = reqwest::blocking::Client::builder()
            .build()
            .expect("client builds");
        let mock = spawn_probe_mock(&[
            ("/search?format=rss", 200, "<html>consent page</html>"),
            ("/search", 200, "<html>consent page</html>"),
        ]);
        // The endpoint carries the same path shape as the pinned production
        // literal (`https://www.bing.com/search`), so the mock's routes key
        // on `/search` exactly like the real lane.
        let endpoint = format!("{}/search", mock.base_url);
        let probe = run_bing_probe_at(&client, &endpoint);
        assert!(!probe.ok);
        assert_eq!(probe.code, "http_error");
        assert_eq!(probe.detail.as_deref(), Some("HTTP 200"));
        assert_eq!(probe.verified, VERIFIED_LIVE_PROBE);
        assert_eq!(mock.hits_for("/search?format=rss"), 1);
        assert_eq!(
            mock.hits_for("/search"),
            0,
            "a carried body must not be re-probed on the bare endpoint"
        );
    }

    /// The inverse lie the carry protects against: a marker-free non-RSS
    /// body on the rss channel while the bare SERP still works must NOT let
    /// the probe report green over an engine that parses the carried body
    /// into zero entries. The probe judges the carried body itself — here
    /// it carries results, so `ok` with no second request; the pre-fix
    /// always-refetch shape would show 2 requests.
    #[test]
    fn bing_probe_carries_a_results_bearing_body_without_a_refetch() {
        let client = reqwest::blocking::Client::builder()
            .build()
            .expect("client builds");
        let mock = spawn_probe_mock(&[
            ("/search?format=rss", 200, BING_TEST_HTML_RESULT),
            ("/search", 200, BING_TEST_HTML_RESULT),
        ]);
        let endpoint = format!("{}/search", mock.base_url);
        let probe = run_bing_probe_at(&client, &endpoint);
        assert!(
            probe.ok,
            "the carried results-bearing body must be judged ok (code {:?}, detail {:?})",
            probe.code, probe.detail
        );
        assert_eq!(probe.code, "ok");
        assert_eq!(mock.hits_for("/search?format=rss"), 1);
        assert_eq!(
            mock.hits_for("/search"),
            0,
            "the engine's carried-body path never refetches the bare endpoint"
        );
    }

    /// The fallback's failure is what gets reported: when the HTML channel
    /// answers after an unusable RSS channel, the row's status/detail
    /// reflect the final request (HTTP 404 here), never a stale RSS-channel
    /// fact.
    #[test]
    fn bing_probe_reports_the_final_fallback_status_on_failure() {
        let client = reqwest::blocking::Client::builder()
            .build()
            .expect("client builds");
        let mock = spawn_probe_mock(&[
            ("/search?format=rss", 200, BING_TEST_EMPTY_RSS),
            ("/search", 404, "{}"),
        ]);
        // The endpoint carries the same path shape as the pinned production
        // literal (`https://www.bing.com/search`), so the mock's routes key
        // on `/search` exactly like the real lane.
        let endpoint = format!("{}/search", mock.base_url);
        let probe = run_bing_probe_at(&client, &endpoint);
        assert!(!probe.ok);
        assert_eq!(probe.code, "http_error");
        assert_eq!(
            probe.detail.as_deref(),
            Some("HTTP 404"),
            "the detail must reflect the final (HTML) request"
        );
        assert_eq!(mock.hits_for("/search?format=rss"), 1);
        assert_eq!(mock.hits_for("/search"), 1);
    }

    /// The single normalization both credential lanes write through.
    ///
    /// This is a unit test rather than a contract test on purpose: observing
    /// the stored bytes end to end would mean writing to the real OS keychain
    /// (`SystemCredentialStore` has no test backdoor — it only falls back to
    /// file storage when the OS keyring `probe()` fails), which no test in
    /// this crate is allowed to do. So the normalization is pinned here and
    /// the wiring is enforced by every `.set(` call site in this module
    /// (`models add`, `models edit`, `settings search set`) passing a value
    /// that went through `secret_for_storage(...)`.
    ///
    /// The trailing newline is the case that mattered: `support::resolve_secret`
    /// trims BOTH of its lanes (`--api-key-env` and stdin — environment
    /// secrets routinely carry a trailing newline from `read KEY < key.txt`, a
    /// CI secret store mount, or a `.env` loader), and a value that dodged
    /// that trim 401s every request while `settings search test` — which
    /// trims on read — still reports the provider as `configured`.
    /// The `models test` probe must carry the `x-opencode-session` header on
    /// OpenCode gateway base URLs (the Go gateway 400s `MissingSessionID`
    /// without it — the GUI probe this lane mirrors attaches it) and must
    /// NOT carry it anywhere else. Header value parity with the GUI comes
    /// from the shared deterministic derivation (`opencode_session_id_for`
    /// over the same `connection-test` key), so this pin is shape + presence;
    /// the value derivation is pinned app-side. Building the request never
    /// sends it.
    #[test]
    fn connection_probe_carries_the_opencode_session_header_on_gateway_urls() {
        let client = connection_client().expect("probe client singleton");
        for (base_url, on_gateway) in [
            ("https://opencode.ai/zen/go/v1", true),
            ("https://gateway.opencode.ai/zen/v1", true),
            ("https://api.example.com/v1", false),
            ("https://opencode.ai/docs", false),
        ] {
            let parsed =
                reqwest::Url::parse(&pinvou3_lib::model_probe::models_probe_url(base_url)).unwrap();
            let request = connection_probe_request(client, &parsed, base_url, "sk-test")
                .build()
                .unwrap();
            assert_eq!(
                request.headers().get("x-opencode-session").is_some(),
                on_gateway,
                "{base_url}"
            );
        }
    }

    /// `models test` does NOT follow redirects (round-4 review, the GUI
    /// `probe_model_connection` mirror — it switched to `Policy::none()`
    /// this PR): the lane carries `x-api-key` for anthropic official hosts,
    /// and reqwest strips only the Authorization/Cookie family on a
    /// cross-origin redirect, so a followed 302 would re-send those custom
    /// headers to a host the user never named. With redirects off the 3xx
    /// arrives as the final response and the shared status ladder
    /// classifies it as `redirect` — status handling unchanged, one hop
    /// fewer (a second hop would answer 404 here and read
    /// `endpoint_not_found`).
    /// A `/models` 302 WITH a `location` header pointing at a second in-mock
    /// path (everything else answers 404): the queue mock cannot emit headers,
    /// and a bare 302 without `location` is terminal under reqwest's default
    /// follow policy too - a no-follow pin fed by that shape never bites
    /// (round-4 mutation: deleting `Policy::none()` stayed green). This mock
    /// makes the second hop real.
    fn spawn_connection_redirect_mock() -> (String, std::sync::Arc<DiscoverMockLog>) {
        use std::io::Read as _;
        use std::sync::Arc;

        let listener =
            std::net::TcpListener::bind("127.0.0.1:0").expect("bind redirect mock listener");
        let addr = listener.local_addr().expect("redirect mock listener addr");
        let log = Arc::new(DiscoverMockLog::default());
        let log_thread = log.clone();
        std::thread::spawn(move || {
            for stream in listener.incoming().take(20) {
                let Ok(mut stream) = stream else { continue };
                let mut buf = Vec::new();
                let mut chunk = [0u8; 8192];
                loop {
                    match stream.read(&mut chunk) {
                        Ok(0) | Err(_) => break,
                        Ok(n) => buf.extend_from_slice(&chunk[..n]),
                    }
                    if buf.windows(4).any(|window| window == b"\r\n\r\n") {
                        break;
                    }
                }
                let request = String::from_utf8_lossy(&buf).into_owned();
                let target = request
                    .split("\r\n")
                    .next()
                    .unwrap_or("")
                    .split_whitespace()
                    .nth(1)
                    .unwrap_or("")
                    .to_owned();
                let path = target.split('?').next().unwrap_or("").to_owned();
                {
                    let mut hits = log_thread.hits.lock().unwrap_or_else(|p| p.into_inner());
                    *hits.entry(path.clone()).or_insert(0) += 1;
                }
                let response = if path == "/models" {
                    format!(
                        "HTTP/1.1 302 Found\r\nlocation: http://{}/elsewhere\r\ncontent-length: 0\r\nconnection: close\r\n\r\n",
                        addr
                    )
                } else {
                    "HTTP/1.1 404 Not Found\r\ncontent-type: application/json\r\ncontent-length: 2\r\nconnection: close\r\n\r\n{}".to_owned()
                };
                let _ = std::io::Write::write_all(&mut stream, response.as_bytes());
                let _ = std::io::Write::flush(&mut stream);
            }
        });
        (format!("http://{addr}"), log)
    }

    /// The discover-lane twin of [`spawn_connection_redirect_mock`]: a
    /// `/models` 302 WITH a `location` header pointing at a second in-mock
    /// path (everything else answers 404). The queue mock cannot emit
    /// headers, and a bare 302 without `location` is terminal under
    /// reqwest's default follow policy too — the discover-lane no-follow
    /// pin fed by that shape never bit (round-5 mutation: deleting
    /// `Policy::none()` from `discovery_client` stayed green). Discover is
    /// the lane that carries `x-api-key` / `x-goog-api-key` custom headers,
    /// which reqwest does NOT strip on a redirect — the lane where a
    /// followed hop is the credential-leak hazard this policy exists for.
    fn spawn_discover_redirect_mock() -> (String, std::sync::Arc<DiscoverMockLog>) {
        use std::io::Read as _;
        use std::sync::Arc;

        let listener = std::net::TcpListener::bind("127.0.0.1:0")
            .expect("bind discover redirect mock listener");
        let addr = listener
            .local_addr()
            .expect("discover redirect mock listener addr");
        let log = Arc::new(DiscoverMockLog::default());
        let log_thread = log.clone();
        std::thread::spawn(move || {
            for stream in listener.incoming().take(20) {
                let Ok(mut stream) = stream else { continue };
                let mut buf = Vec::new();
                let mut chunk = [0u8; 8192];
                loop {
                    match stream.read(&mut chunk) {
                        Ok(0) | Err(_) => break,
                        Ok(n) => buf.extend_from_slice(&chunk[..n]),
                    }
                    if buf.windows(4).any(|window| window == b"\r\n\r\n") {
                        break;
                    }
                }
                let request = String::from_utf8_lossy(&buf).into_owned();
                let target = request
                    .split("\r\n")
                    .next()
                    .unwrap_or("")
                    .split_whitespace()
                    .nth(1)
                    .unwrap_or("")
                    .to_owned();
                let path = target.split('?').next().unwrap_or("").to_owned();
                {
                    let mut hits = log_thread.hits.lock().unwrap_or_else(|p| p.into_inner());
                    *hits.entry(path.clone()).or_insert(0) += 1;
                }
                let response = if path == "/models" {
                    format!(
                        "HTTP/1.1 302 Found\r\nlocation: http://{}/elsewhere\r\ncontent-length: 0\r\nconnection: close\r\n\r\n",
                        addr
                    )
                } else {
                    "HTTP/1.1 404 Not Found\r\ncontent-type: application/json\r\ncontent-length: 2\r\nconnection: close\r\n\r\n{}".to_owned()
                };
                let _ = std::io::Write::write_all(&mut stream, response.as_bytes());
                let _ = std::io::Write::flush(&mut stream);
            }
        });
        (format!("http://{addr}"), log)
    }

    #[test]
    fn models_test_redirect_is_not_followed_and_classifies_as_redirect() {
        let (base, log) = spawn_connection_redirect_mock();
        let probe = run_connection_probe(&base, "");
        assert!(!probe.ok, "a redirect is not a successful probe");
        assert_eq!(probe.code, "redirect");
        assert_eq!(probe.http_status, Some(302));
        assert_eq!(log.hits_for("/models"), 1, "no second hop was followed");
        assert_eq!(
            log.hits_for("/elsewhere"),
            0,
            "the location target must never be requested"
        );
    }

    #[test]
    fn secret_for_storage_strips_the_whitespace_ci_secrets_carry() {
        assert_eq!(secret_for_storage("sk-abc123\n"), "sk-abc123");
        assert_eq!(secret_for_storage("sk-abc123\r\n"), "sk-abc123");
        assert_eq!(secret_for_storage("  sk-abc123  "), "sk-abc123");
        // Interior characters are never touched: only the edges are noise.
        assert_eq!(secret_for_storage("sk-a b\tc"), "sk-a b\tc");
        assert_eq!(secret_for_storage("sk-abc123"), "sk-abc123");
        // A whitespace-only value normalizes to empty, which is what makes
        // `apply_new_model_credential` mark the model `missing` instead of
        // storing a blank secret and reporting it as configured.
        assert_eq!(secret_for_storage(" \n\t "), "");
    }

    /// Minimal loopback HTTP mock (std-only, same idea as the GUI's
    /// `models_mock`): each route is `(path, status, body)`; hit counts and
    /// the last Authorization and User-Agent headers per route are recorded
    /// for assertions. A route may name query pairs (`/search?format=rss`)
    /// and then only matches request targets on the same path whose query
    /// carries EVERY declared pair — this is how the bing dual-channel tests
    /// serve different bodies to the engine lane's two channels, which share
    /// one path and differ only in `format=rss`. Query-bearing routes must
    /// be listed before the bare path route (first match wins); queries are
    /// compared as raw `k=v` fragments, which is enough for the ASCII-only
    /// probe parameters.
    struct ProbeMock {
        base_url: String,
        hits: std::sync::Arc<std::sync::Mutex<std::collections::HashMap<String, usize>>>,
        auth: std::sync::Arc<std::sync::Mutex<std::collections::HashMap<String, String>>>,
        user_agent: std::sync::Arc<std::sync::Mutex<std::collections::HashMap<String, String>>>,
        headers: std::sync::Arc<
            std::sync::Mutex<
                std::collections::HashMap<String, std::collections::HashMap<String, String>>,
            >,
        >,
    }

    impl ProbeMock {
        fn hits_for(&self, route: &str) -> usize {
            self.hits
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .get(route)
                .copied()
                .unwrap_or(0)
        }

        fn auth_for(&self, route: &str) -> Option<String> {
            self.auth
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .get(route)
                .cloned()
        }

        fn ua_for(&self, route: &str) -> Option<String> {
            self.user_agent
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .get(route)
                .cloned()
        }

        /// One recorded request header by lowercase name, under the same
        /// route key [`Self::hits_for`] uses.
        fn header_for(&self, route: &str, name: &str) -> Option<String> {
            self.headers
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .get(route)
                .and_then(|headers| headers.get(name))
                .cloned()
        }
    }

    /// Route matching for [`spawn_probe_mock`]: a bare route matches the
    /// request path exactly; a query-bearing route additionally requires
    /// every declared `k=v` pair to appear in the request's query.
    fn probe_mock_route_matches(route: &str, path: &str, query: &str) -> bool {
        match route.split_once('?') {
            Some((route_path, route_query)) => {
                route_path == path
                    && route_query
                        .split('&')
                        .all(|pair| query.split('&').any(|candidate| candidate == pair))
            }
            None => route == path,
        }
    }

    fn spawn_probe_mock(routes: &[(&str, u16, &str)]) -> ProbeMock {
        use std::io::Read;
        use std::sync::{Arc, Mutex};

        let listener =
            std::net::TcpListener::bind("127.0.0.1:0").expect("bind probe mock listener");
        let addr = listener.local_addr().expect("probe mock listener addr");
        let routes: Vec<(String, u16, String)> = routes
            .iter()
            .map(|(path, status, body)| ((*path).to_owned(), *status, (*body).to_owned()))
            .collect();
        let hits: Arc<Mutex<std::collections::HashMap<String, usize>>> =
            Arc::new(Mutex::new(std::collections::HashMap::new()));
        let hits_thread = hits.clone();
        let auth: Arc<Mutex<std::collections::HashMap<String, String>>> =
            Arc::new(Mutex::new(std::collections::HashMap::new()));
        let auth_thread = auth.clone();
        let user_agent: Arc<Mutex<std::collections::HashMap<String, String>>> =
            Arc::new(Mutex::new(std::collections::HashMap::new()));
        let user_agent_thread = user_agent.clone();
        let headers: Arc<
            Mutex<std::collections::HashMap<String, std::collections::HashMap<String, String>>>,
        > = Arc::new(Mutex::new(std::collections::HashMap::new()));
        let headers_thread = headers.clone();
        std::thread::spawn(move || {
            // Each test sends at most two requests; this also bounds the
            // leaked thread.
            for stream in listener.incoming().take(8) {
                let Ok(mut stream) = stream else { continue };
                let mut buf = Vec::new();
                let mut chunk = [0u8; 1024];
                while let Ok(n) = stream.read(&mut chunk) {
                    if n == 0 {
                        break;
                    }
                    buf.extend_from_slice(&chunk[..n]);
                    if buf.windows(4).any(|window| window == b"\r\n\r\n") {
                        break;
                    }
                }
                let request = String::from_utf8_lossy(&buf);
                let target = request.split_whitespace().nth(1).unwrap_or("");
                let (path, query) = target.split_once('?').unwrap_or((target, ""));
                let found = routes
                    .iter()
                    .find(|(route, _, _)| probe_mock_route_matches(route, path, query));
                // Facts are recorded under the matched route (the request
                // path when nothing matched, the default-404 case), so the
                // dual-channel tests can tell which channel a hit belongs
                // to. Bare-path routes keep their historical keys.
                let record_key = found
                    .map(|(route, _, _)| route.clone())
                    .unwrap_or_else(|| path.to_owned());
                *hits_thread
                    .lock()
                    .unwrap_or_else(|p| p.into_inner())
                    .entry(record_key.clone())
                    .or_insert(0) += 1;
                // One lowercase-name map of the request headers, recorded per
                // matched route so the bing dual-channel tests can assert the
                // engine's full fingerprint (UA + Accept + Accept-Language)
                // per channel; the auth/UA lanes keep their accessors.
                let headers: std::collections::HashMap<String, String> = request
                    .lines()
                    .skip(1)
                    .filter_map(|line| {
                        line.split_once(':').map(|(name, value)| {
                            (name.trim().to_ascii_lowercase(), value.trim().to_owned())
                        })
                    })
                    .collect();
                headers_thread
                    .lock()
                    .unwrap_or_else(|p| p.into_inner())
                    .insert(record_key.clone(), headers.clone());
                if let Some(value) = headers.get("authorization") {
                    auth_thread
                        .lock()
                        .unwrap_or_else(|p| p.into_inner())
                        .insert(record_key.clone(), value.clone());
                }
                if let Some(value) = headers.get("user-agent") {
                    user_agent_thread
                        .lock()
                        .unwrap_or_else(|p| p.into_inner())
                        .insert(record_key, value.clone());
                }
                let (status, body) = found.map_or((404, "{}".to_owned()), |(_, status, body)| {
                    (*status, body.clone())
                });
                let response = format!(
                    "HTTP/1.1 {status}\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = std::io::Write::write_all(&mut stream, response.as_bytes());
            }
        });
        ProbeMock {
            base_url: format!("http://{addr}"),
            hits,
            auth,
            user_agent,
            headers,
        }
    }

    #[test]
    fn fetch_v1_models_falls_back_to_root_models_on_404() {
        // Non-v1 version roots such as glm /api/paas/v4 or Ark /api/v3:
        // appending /v1 always 404s and the model list lives at
        // {base}/models — the single fallback must hit, mirroring the GUI's
        // `fetch_v1_models_falls_back_to_root_models_on_404`.
        let mock = spawn_probe_mock(&[
            ("/v1/models", 404, "{}"),
            ("/models", 200, r#"{"data":[{"id":"glm-4.7"}]}"#),
        ]);
        let probe = fetch_v1_models(&mock.base_url, Some("route-key"));
        let value = probe
            .body()
            .expect("after 404 the fallback to {base}/models must happen");
        assert_eq!(value["data"][0]["id"], "glm-4.7");
        assert_eq!(mock.hits_for("/v1/models"), 1);
        assert_eq!(mock.hits_for("/models"), 1);
        assert_eq!(
            mock.auth_for("/models").as_deref(),
            Some("Bearer route-key"),
            "the fallback request must carry the same-origin credentials, never silently degrade to anonymous"
        );
    }

    #[test]
    fn fetch_v1_models_auth_failure_does_not_retry_alt_path() {
        let mock = spawn_probe_mock(&[
            ("/v1/models", 401, "{}"),
            ("/models", 200, r#"{"data":[{"id":"x"}]}"#),
        ]);
        // A 401 is reported as `AuthRequired`, not as "no facts": it is the
        // signal `probe-local` needs in order to refuse to answer `generic`.
        assert_eq!(
            fetch_v1_models(&mock.base_url, None),
            V1ModelsProbe::AuthRequired
        );
        assert_eq!(
            mock.hits_for("/models"),
            0,
            "401 is an auth problem; switching paths cannot help, no retry"
        );
    }

    /// The 4 MiB probe body cap ([`PROBE_BODY_CAP_BYTES`]) had no test: a
    /// regression to an unbounded read would have passed CI. Over-cap is a
    /// `Miss` like any other unusable answer, never a parse of the truncation.
    #[test]
    fn fetch_v1_models_over_the_body_cap_is_a_miss() {
        let oversized = format!("{{\"data\":\"{}\"}}", "A".repeat(PROBE_BODY_CAP_BYTES + 1));
        let mock = spawn_probe_mock(&[("/v1/models", 200, &oversized)]);
        assert_eq!(
            fetch_v1_models(&mock.base_url, None),
            V1ModelsProbe::Miss,
            "a body over PROBE_BODY_CAP_BYTES must be a Miss"
        );
        assert_eq!(
            mock.hits_for("/v1/models"),
            1,
            "the request itself was fine; only the body was over the cap"
        );
    }

    /// The 401 carried by the FALLBACK candidate must classify the same way
    /// as one carried by the primary: a non-`/v1` root (glm `/api/paas/v4`,
    /// Ark `/api/v3`) reaches its real model list only on the second
    /// candidate, so losing the signal there would put exactly those
    /// endpoints back on the silent `generic` answer.
    #[test]
    fn fetch_v1_models_reports_auth_required_from_the_fallback_candidate() {
        let mock = spawn_probe_mock(&[("/v1/models", 404, "{}"), ("/models", 403, "{}")]);
        assert_eq!(
            fetch_v1_models(&mock.base_url, None),
            V1ModelsProbe::AuthRequired
        );
        assert_eq!(mock.hits_for("/v1/models"), 1);
        assert_eq!(mock.hits_for("/models"), 1);
    }

    #[test]
    fn fetch_v1_models_v1_shaped_base_has_no_alt_path() {
        // A configured root ending in /v1: the primary candidate is
        // {base}/models == the mock's "/v1/models"; on 404 no second path
        // may ever appear (no fallback beyond /v1/models).
        let mock = spawn_probe_mock(&[("/v1/models", 404, "{}")]);
        let base = format!("{}/v1", mock.base_url);
        assert_eq!(fetch_v1_models(&base, None), V1ModelsProbe::Miss);
        assert_eq!(mock.hits_for("/v1/models"), 1);
        assert_eq!(
            mock.hits_for("/models"),
            0,
            "a /v1-shaped configured root has a single candidate, no fallback path"
        );
    }

    /// Pins the signature-exclusivity priority the GUI's
    /// `select_local_server_kind` implements (demoted-Ollama order, GUI #686).
    /// Parallelizing the candidate probes ([`probe_candidates`]) means every
    /// candidate now runs even when an earlier one hit, so the ORDER is the
    /// only thing left deciding the answer — if it drifts, a host that matches
    /// two signatures silently changes kind. Each case below sets one hit plus
    /// every LOWER-priority hit, so it fails if the entry is demoted below any
    /// of them.
    #[test]
    fn local_server_kind_priority_order_is_pinned() {
        let vllm_body = || {
            V1ModelsProbe::Body(serde_json::json!({
                "data": [{ "id": "m", "owned_by": "vllm" }]
            }))
        };
        let lmdeploy_body = || {
            V1ModelsProbe::Body(serde_json::json!({
                "data": [{ "id": "m", "owned_by": "lmdeploy" }]
            }))
        };
        let tachyon_body = || {
            V1ModelsProbe::Body(serde_json::json!({
                "data": [{ "id": "m", "owned_by": "tachyon" }]
            }))
        };
        // Everything hits at once: the highest-priority candidate wins.
        let all = ProbeCandidateHits {
            docker_mgmt_shape: true,
            ollama: true,
            lmstudio_v0: true,
            koboldcpp: true,
            llamacpp: true,
            sglang: true,
            v1_models: vllm_body(),
            panicked: false,
        };
        assert_eq!(
            select_local_server_kind_from_hits(&all),
            "dockermodelrunner"
        );
        let cases: &[(&str, ProbeCandidateHits)] = &[
            (
                "lmstudio",
                ProbeCandidateHits {
                    ollama: true,
                    lmstudio_v0: true,
                    koboldcpp: true,
                    llamacpp: true,
                    sglang: true,
                    v1_models: vllm_body(),
                    ..Default::default()
                },
            ),
            (
                "koboldcpp",
                ProbeCandidateHits {
                    ollama: true,
                    koboldcpp: true,
                    llamacpp: true,
                    sglang: true,
                    v1_models: vllm_body(),
                    ..Default::default()
                },
            ),
            (
                "llamacpp",
                ProbeCandidateHits {
                    ollama: true,
                    llamacpp: true,
                    sglang: true,
                    v1_models: vllm_body(),
                    ..Default::default()
                },
            ),
            (
                // Tachyon outranks SGLang (the GUI's ordering): the case
                // sets every LOWER-priority hit, including the sglang
                // signature a new Tachyon package coincidentally satisfies.
                "tachyon",
                ProbeCandidateHits {
                    ollama: true,
                    sglang: true,
                    v1_models: tachyon_body(),
                    ..Default::default()
                },
            ),
            (
                "sglang",
                ProbeCandidateHits {
                    ollama: true,
                    sglang: true,
                    v1_models: vllm_body(),
                    ..Default::default()
                },
            ),
            // LMDeploy outranks vLLM, and both are read off the SAME shared
            // /v1/models body (fetched once, like the GUI).
            (
                "lmdeploy",
                ProbeCandidateHits {
                    ollama: true,
                    v1_models: V1ModelsProbe::Body(serde_json::json!({
                        "data": [
                            { "id": "a", "owned_by": "lmdeploy" },
                            { "id": "b", "owned_by": "vllm" },
                        ]
                    })),
                    ..Default::default()
                },
            ),
            (
                "vllm",
                ProbeCandidateHits {
                    ollama: true,
                    v1_models: vllm_body(),
                    ..Default::default()
                },
            ),
            // Ollama is deliberately LAST among the specific signatures: the
            // /api/tags shim of a wrapped deployment must not shadow a stronger
            // engine, and a bare /api/tags hit only wins when it is alone.
            (
                "ollama",
                ProbeCandidateHits {
                    ollama: true,
                    ..Default::default()
                },
            ),
            ("generic", ProbeCandidateHits::default()),
        ];
        for (expected, hits) in cases {
            assert_eq!(
                select_local_server_kind_from_hits(hits),
                *expected,
                "priority order changed around {expected}"
            );
        }
        assert_eq!(
            select_local_server_kind_from_hits(&ProbeCandidateHits {
                v1_models: lmdeploy_body(),
                ..Default::default()
            }),
            "lmdeploy"
        );
    }

    /// GUI #686 parity pin: model-store containers wrap the real engine behind
    /// an Ollama-compatible `/api/tags` shim, so a stronger signature (SGLang's
    /// `/get_server_info`, vLLM's owned_by) must win over the shim — otherwise
    /// the deployment is silently routed onto the ollama wire (boolean-only
    /// wire, reasoning_content inlined into answer text). A bare `/api/tags`
    /// hit with no stronger signature stays Ollama.
    #[test]
    fn local_server_kind_stronger_signatures_win_over_ollama_shim() {
        let shimmed = || ProbeCandidateHits {
            ollama: true,
            ..Default::default()
        };
        assert_eq!(
            select_local_server_kind_from_hits(&ProbeCandidateHits {
                sglang: true,
                ..shimmed()
            }),
            "sglang",
            "an /api/tags shim must not shadow the sglang /get_server_info signature"
        );
        assert_eq!(
            select_local_server_kind_from_hits(&ProbeCandidateHits {
                v1_models: V1ModelsProbe::Body(serde_json::json!({
                    "data": [{ "id": "m", "owned_by": "vllm" }]
                })),
                ..shimmed()
            }),
            "vllm",
            "an /api/tags shim must not shadow the vLLM owned_by signature"
        );
        assert_eq!(
            select_local_server_kind_from_hits(&shimmed()),
            "ollama",
            "a bare /api/tags hit with no stronger signature stays Ollama"
        );
    }

    /// The honesty rule behind the priority table: when no signature matched
    /// AND the one universal endpoint answered with an auth challenge, the
    /// probe learned nothing and must not report `generic`.
    #[test]
    fn local_server_kind_reports_unknown_authenticated_instead_of_generic() {
        assert_eq!(
            select_local_server_kind_from_hits(&ProbeCandidateHits {
                v1_models: V1ModelsProbe::AuthRequired,
                ..Default::default()
            }),
            LOCAL_KIND_UNKNOWN_AUTHENTICATED,
        );
        // An auth challenge never overrides a signature that DID match: the
        // server identified itself on its native endpoint, which is a fact
        // the 401 does not take away.
        assert_eq!(
            select_local_server_kind_from_hits(&ProbeCandidateHits {
                ollama: true,
                v1_models: V1ModelsProbe::AuthRequired,
                ..Default::default()
            }),
            "ollama",
        );
    }

    /// A round whose probe thread panicked is incomplete: with no signature
    /// matched it must answer the probe-failed sentinel, not `generic`, and
    /// a signature that DID match still wins over the panic (the identified
    /// server is a fact the dead probe does not take away).
    #[test]
    fn local_server_kind_reports_probe_failed_when_the_round_is_incomplete() {
        assert_eq!(
            select_local_server_kind_from_hits(&ProbeCandidateHits {
                panicked: true,
                ..Default::default()
            }),
            LOCAL_KIND_PROBE_FAILED,
        );
        assert_eq!(
            select_local_server_kind_from_hits(&ProbeCandidateHits {
                ollama: true,
                panicked: true,
                ..Default::default()
            }),
            "ollama",
        );
        assert_eq!(
            select_local_server_kind_from_hits(&ProbeCandidateHits::default()),
            "generic",
            "a complete all-miss round is still a legitimate generic"
        );
    }

    /// End to end for the misclassification in the finding: an
    /// api-key-protected local server (every endpoint 401) probed with no
    /// credential used to answer `{"kind":"generic"}` with exit 0 — a
    /// silently wrong classification rather than an error. It must now report
    /// that it could not classify, fail, and name the flags that would let
    /// the next run succeed.
    ///
    /// Loopback-only and driven by the same std-only mock the other probe
    /// tests use, so it needs no external network.
    #[test]
    fn probe_local_refuses_to_classify_an_endpoint_that_401s_everything() {
        let mock = spawn_probe_mock(&[("/v1/models", 401, "{}")]);
        let outcome = probe_local(
            &SystemCredentialStore::new(),
            Some(&mock.base_url),
            None,
            None,
            OutputMode::Json,
        )
        .expect("a completed probe is a result, not a command failure");
        assert_eq!(
            outcome.exit_code,
            ExitCode::Failed,
            "an unclassifiable endpoint must not exit 0: {}",
            outcome.stdout
        );
        let value: serde_json::Value =
            serde_json::from_str(&outcome.stdout).expect("single-line json");
        assert_eq!(value["kind"], LOCAL_KIND_UNKNOWN_AUTHENTICATED);
        assert_eq!(value["authenticated"], false);
        assert!(
            value["detail"].as_str().is_some_and(
                |detail| detail.contains("--model") && detail.contains("--api-key-env")
            ),
            "the detail must name the flags that supply a credential: {}",
            outcome.stdout
        );
    }

    /// Every probe lane now reuses a process-wide singleton, not per-request
    /// clients: the GUI memoizes `shared_probe_client`, while the mirror
    /// rebuilt a `reqwest::blocking::Client` — pool, internal runtime thread
    /// and all — inside `get_json`, i.e. once per candidate request, for
    /// `models test` and the api-key lanes of `settings search test` alike.
    #[test]
    fn every_probe_lane_reuses_one_client() {
        assert!(std::ptr::eq(
            connection_client().expect("connection client builds"),
            connection_client().expect("connection client rebuilds")
        ));
        assert!(std::ptr::eq(
            search_probe_client().expect("search client builds"),
            search_probe_client().expect("search client rebuilds")
        ));
        assert!(std::ptr::eq(
            probe_client().expect("probe client builds"),
            probe_client().expect("probe client rebuilds")
        ));
        // Different lanes have different timeouts, so they must be distinct
        // clients; if two lanes shared one, one of the two timeouts would
        // silently win.
        assert!(!std::ptr::eq(
            connection_client().expect("connection client"),
            probe_client().expect("local probe client")
        ));
    }

    /// Bounds the wall time of one `probe-local` round against HUNG local
    /// listeners (bind, never accept, never answer): a probe request hangs
    /// until the per-probe 3 s timeout fires. The seven candidates are
    /// independent requests, so the concurrent fan-out in
    /// `probe_candidates` is bounded by ONE timeout window (plus at most one
    /// extra for `fetch_v1_models`'s path fallback); the sequential loop the
    /// module had before cost 7 windows. The assertions therefore fail if
    /// the probes regress to running one after another.
    ///
    /// Uses only loopback TCP listeners the test process itself binds — no
    /// external network (the same rule the other probe tests follow).
    #[test]
    fn probe_candidates_round_is_bounded_by_one_timeout_window() {
        /// One listener that accepts nothing: the request connects (kernel
        /// backlog) and then waits for a response that never arrives, which
        /// is exactly what a hung endpoint looks like to the client.
        struct HungListener(std::net::TcpListener);
        impl HungListener {
            fn spawn() -> Self {
                let listener =
                    std::net::TcpListener::bind("127.0.0.1:0").expect("bind hung listener");
                Self(listener)
            }
            fn base_url(&self) -> String {
                format!(
                    "http://{}",
                    self.0.local_addr().expect("hung listener addr")
                )
            }
        }
        // Dropping the listener closes the backlog sockets, releasing the
        // probe threads.

        let hung = HungListener::spawn();
        // The DMR probe fires only on port 12434; it will miss (refused) and
        // return false, which is fine — every other candidate hangs its full
        // timeout window against the listener.
        let url = hung.base_url();
        let started = std::time::Instant::now();
        let hits = probe_candidates(&url, None);
        let elapsed = started.elapsed();
        // One timeout window is ~3 s. The fan-out must stay comfortably
        // under TWO windows even on a loaded CI machine (an extra window is
        // the floor for `fetch_v1_models`'s 404 fallback), while the
        // sequential lower bound is 7 windows. Asserting < 5 s fails only
        // when probes actually serialize (7 x 3 s = 21 s).
        assert!(
            // Two windows + margin: the sequential regression this guards
            // against costs 21s, so precision is unnecessary — and a tight
            // ceiling flaked on loaded runners where 7 threads each sleep
            // out a 3s timeout (round-37 review).
            elapsed < Duration::from_secs(8),
            "one probe round took {elapsed:?} against a hung endpoint; the candidates \
             must share one timeout window, not run one after another"
        );
        // And the round must still have waited for the slowest single probe:
        // a result that came back instantly would mean the probes failed for
        // the wrong reason (e.g. an immediate error), not a timeout run.
        assert!(
            elapsed >= Duration::from_secs(3),
            "the round returned in {elapsed:?}; the hung endpoint means nothing can \
             answer before the timeout window"
        );
        assert_eq!(hits, ProbeCandidateHits::default());
        drop(hung);
    }

    /// The four API providers send a REAL request built from the product's
    /// own search endpoints and auth schemes
    /// (`CodeWhale/crates/tui/src/tools/web_search.rs`). Pinning the shapes
    /// here is what stops the lane from quietly becoming presence-only again:
    /// a probe that does not carry the key cannot validate it.
    #[test]
    fn search_api_requests_carry_the_key_for_every_api_provider() {
        let client = reqwest::blocking::Client::builder()
            .build()
            .expect("client builds");
        // Bing has no api-key form (no documented endpoint); it is routed to
        // the scrape probe instead.
        assert!(search_api_endpoint(SearchProvider::Bing).is_none());
        for (provider, host) in [
            (SearchProvider::Tavily, "api.tavily.com"),
            (SearchProvider::Bocha, "api.bochaai.com"),
            (SearchProvider::Metaso, "metaso.cn"),
            (SearchProvider::Baidu, "qianfan.baidubce.com"),
        ] {
            let request = search_api_request_at(
                &client,
                provider,
                "probe-key",
                search_api_endpoint(provider).expect("documented endpoint"),
            )
            .unwrap_or_else(|| panic!("{} must build a request", provider.as_str()))
            .build()
            .unwrap_or_else(|_| panic!("{} request must build", provider.as_str()));
            assert_eq!(request.method(), reqwest::Method::POST);
            assert_eq!(
                request.url().host_str(),
                Some(host),
                "{} must probe its documented endpoint",
                provider.as_str()
            );
            let body = request
                .body()
                .and_then(reqwest::blocking::Body::as_bytes)
                .map(|bytes| String::from_utf8_lossy(bytes).into_owned())
                .unwrap_or_default();
            let authorization = request
                .headers()
                .get(reqwest::header::AUTHORIZATION)
                .and_then(|value| value.to_str().ok())
                .unwrap_or_default()
                .to_owned();
            assert!(
                authorization.contains("probe-key") || body.contains("probe-key"),
                "{} probe must present the key (Tavily in the body, the rest as a bearer)",
                provider.as_str()
            );
            // Never both: duplicating a secret across header and body is how
            // one of the two ends up in a log.
            assert!(
                !(authorization.contains("probe-key") && body.contains("probe-key")),
                "{} must carry the key in exactly one place",
                provider.as_str()
            );
        }
    }

    /// Metaso, Bocha and Baidu answer `HTTP 200` with a business error code
    /// in the body when the key is rejected (Metaso `code: 2005`) or the
    /// quota is gone — the product's own web-search path treats those bodies
    /// as failures (`CodeWhale/crates/tui/src/tools/web_search.rs`
    /// `run_metaso_search` / `bocha_error_message` / `baidu_error_message`).
    /// A probe that classifies only the HTTP status reports a rejected key as
    /// `ok: true` from a command named `test`. Each case below drives the
    /// full request→classification lane against canned bodies on loopback.
    #[test]
    fn search_probe_classifies_error_bodies_as_not_ok() {
        let cases: &[(SearchProvider, &str, &str)] = &[
            // Metaso `2005`: the API key was rejected (invalid/expired).
            (
                SearchProvider::Metaso,
                r#"{"code":2005,"message":"api key rejected"}"#,
                "key_rejected",
            ),
            // Metaso daily-quota body (upstream `3003` arm).
            (
                SearchProvider::Metaso,
                r#"{"code":3003,"message":"daily limit"}"#,
                "quota_exhausted",
            ),
            // Metaso error body with a code the probe does not special-case:
            // still not ok, with the code and message carried into the detail.
            (
                SearchProvider::Metaso,
                r#"{"code":42,"message":"other error"}"#,
                "provider_error",
            ),
            // Bocha answers 200 with a non-zero/non-200 business code.
            (
                SearchProvider::Bocha,
                r#"{"code":401,"msg":"Unauthorized"}"#,
                "provider_error",
            ),
            // Baidu puts the business code in `error_code`/`error_msg`.
            (
                SearchProvider::Baidu,
                r#"{"error_code":17,"error_msg":"Open api daily reached"}"#,
                "provider_error",
            ),
        ];
        for (provider, body, expected_code) in cases {
            let name = provider.as_str();
            let mock = spawn_probe_mock(&[("/", 200u16, body)]);
            let probe = run_search_api_probe_at(*provider, "probe-key", &mock.base_url);
            assert!(
                !probe.ok,
                "{name}: a 200 body carrying a business error code must not pass the test: {:?}",
                probe.detail
            );
            assert_eq!(
                probe.code, *expected_code,
                "{name}: {body} must classify as {expected_code}"
            );
            // The refusal must be truthful: the provider's own code/message
            // text is the evidence behind the classification.
            let detail = probe.detail.as_deref().unwrap_or("");
            if *expected_code == "provider_error" {
                assert!(!detail.is_empty(), "{name}: detail must not be empty");
            }
            if *expected_code == "key_rejected" {
                assert!(
                    detail.contains("2005"),
                    "the detail must carry the provider's code: {detail}"
                );
            }
            assert_eq!(probe.verified, VERIFIED_LIVE_PROBE);
            assert_eq!(
                mock.auth_for("/").as_deref(),
                Some("Bearer probe-key"),
                "{name}: the probe must actually sign with the key"
            );
        }
    }

    /// The happy path the classification must not over-reject: a 2xx body
    /// without a business error code stays `ok: true`, with the per-provider
    /// success codes (Bocha's literal `200`, Baidu's and Metaso's `0`) in the
    /// same shapes the product accepts.
    #[test]
    fn search_probe_accepts_clean_success_bodies() {
        let cases: &[(SearchProvider, &str)] = &[
            (SearchProvider::Tavily, r#"{"results":[]}"#),
            (SearchProvider::Metaso, r#"{"code":0,"webpages":[]}"#),
            (
                SearchProvider::Bocha,
                r#"{"code":200,"data":{"webPages":[]}}"#,
            ),
            (SearchProvider::Baidu, r#"{"error_code":0,"references":[]}"#),
        ];
        for (provider, body) in cases {
            let name = provider.as_str();
            let mock = spawn_probe_mock(&[("/", 200u16, body)]);
            let probe = run_search_api_probe_at(*provider, "probe-key", &mock.base_url);
            assert!(
                probe.ok,
                "{name}: a clean success body must pass the probe: {:?}",
                probe.detail
            );
            assert_eq!(probe.code, "ok");
            assert_eq!(probe.verified, VERIFIED_LIVE_PROBE);
        }
    }

    /// The 4 MiB cap ([`PROBE_BODY_CAP_BYTES`]) had no teeth on the search
    /// lane: a regression to an unbounded `response.text()` would have passed
    /// CI. Over-cap is its own honest failure — never `ok: true` from parsing
    /// the truncation (Tavily is the sharpest canary here: with no business
    /// error codes, a truncated parse would pass the probe).
    #[test]
    fn search_probe_over_the_body_cap_fails_the_probe() {
        let oversized = format!(
            "{{\"results\":\"{}\"}}",
            "A".repeat(PROBE_BODY_CAP_BYTES + 1)
        );
        let mock = spawn_probe_mock(&[("/", 200u16, &oversized)]);
        let probe = run_search_api_probe_at(SearchProvider::Tavily, "probe-key", &mock.base_url);
        assert!(
            !probe.ok,
            "a body over PROBE_BODY_CAP_BYTES must fail the probe: {:?}",
            probe.detail
        );
        assert_eq!(probe.code, "response_too_large");
        assert_eq!(probe.verified, VERIFIED_LIVE_PROBE);
        assert_eq!(
            mock.hits_for("/"),
            1,
            "the request itself was fine; only the body was over the cap"
        );
    }

    #[test]
    fn loopback_guard_parses_ips_instead_of_prefix_matching() {
        for url in [
            "http://localhost:11434",
            "http://127.0.0.1:8080/v1",
            "http://[::1]:11434",
            "http://127.0.0.2:8000",
        ] {
            assert!(
                is_loopback_url(url, UrlOrigin::Argument).unwrap_or(false),
                "{url} is loopback"
            );
        }
        // A hostname starting with "127." resolves remotely and must be
        // refused — the guard exists so a typo can never probe off-host.
        for url in [
            "http://127.evil.com:8000/v1",
            "http://example.com",
            "http://0.0.0.0:8000",
            "not a url",
        ] {
            assert!(
                !is_loopback_url(url, UrlOrigin::Argument).unwrap_or(false),
                "{url} is not loopback"
            );
        }
    }

    // -------------------------------------------------------------------
    // `models discover` — protocol mapping, parsing, formatting, the
    // classification ladder and the per-protocol shapes. The HTTP lanes run
    // against a std-only loopback mock modeled on `spawn_probe_mock`, with
    // the additions the discovery lanes need: full header capture (the
    // anthropic / gemini auth headers), query recording (the pagination
    // cursors), per-path SEQUENCED responses (the two-page ladders) and a
    // content-length body drain (the Ollama /api/show POSTs).
    // -------------------------------------------------------------------

    /// A `models discover` wire protocol resolves the same way on both
    /// surfaces: the preset table maps only anthropic / gemini to their
    /// native ladders, every wire spelling except `anthropic` stays on the
    /// OpenAI-compatible ladder, and a preset outranks a wire when both are
    /// given (the GUI command's own precedence).
    #[test]
    fn discover_protocol_mapping_is_pinned() {
        assert_eq!(
            protocol_for_preset(ModelPreset::Anthropic),
            DiscoveryProtocol::Anthropic
        );
        assert_eq!(
            protocol_for_preset(ModelPreset::Gemini),
            DiscoveryProtocol::Gemini
        );
        for preset in [
            ModelPreset::LocalVllm,
            ModelPreset::Deepseek,
            ModelPreset::Kimi,
            ModelPreset::OpenaiCompatible,
            ModelPreset::Qwen,
            ModelPreset::Doubao,
            ModelPreset::Minimax,
            ModelPreset::Glm,
            ModelPreset::Mimo,
            ModelPreset::Openai,
            ModelPreset::Xai,
        ] {
            assert_eq!(
                protocol_for_preset(preset),
                DiscoveryProtocol::OpenAiCompatible,
                "{preset:?} walks the OpenAI-compatible ladder"
            );
        }
        assert_eq!(
            protocol_for_wire("anthropic"),
            Some(DiscoveryProtocol::Anthropic)
        );
        assert_eq!(
            protocol_for_wire("openai"),
            Some(DiscoveryProtocol::OpenAiCompatible)
        );
        assert_eq!(
            protocol_for_wire("kimi"),
            Some(DiscoveryProtocol::OpenAiCompatible)
        );
        assert_eq!(
            protocol_for_wire("responses"),
            Some(DiscoveryProtocol::OpenAiCompatible),
            "the GUI's responses wire is OpenAI-compatible on both surfaces"
        );
        assert_eq!(protocol_for_wire(" claude "), None);
        assert_eq!(
            resolve_discovery_protocol(
                Some(ModelPreset::Anthropic),
                Some(DiscoveryProtocol::OpenAiCompatible)
            ),
            DiscoveryProtocol::Anthropic,
            "the preset wins when both flags are given"
        );
        assert_eq!(
            resolve_discovery_protocol(None, Some(DiscoveryProtocol::Anthropic)),
            DiscoveryProtocol::Anthropic
        );
        assert_eq!(
            resolve_discovery_protocol(Some(ModelPreset::LocalVllm), None),
            DiscoveryProtocol::OpenAiCompatible
        );
        assert_eq!(
            resolve_discovery_protocol(None, None),
            DiscoveryProtocol::OpenAiCompatible,
            "neither flag means the OpenAI-compatible default"
        );
    }

    #[test]
    fn discover_parse_accepts_the_documented_flag_surface() {
        let arguments = [
            "models".to_owned(),
            "discover".to_owned(),
            "--base-url".to_owned(),
            " http://127.0.0.1:11434 ".to_owned(),
            "--api-key-env".to_owned(),
            "PINVOU_TEST_DISCOVER_PARSE_KEY".to_owned(),
            "--preset".to_owned(),
            "anthropic".to_owned(),
            "--json".to_owned(),
        ];
        let ModelsCommand::Discover {
            base_url,
            api_key_env,
            preset,
            wire,
            json,
        } = parse(&arguments).expect("the documented flag surface parses")
        else {
            panic!("parse must produce a Discover command");
        };
        assert_eq!(base_url, "http://127.0.0.1:11434", "the value is trimmed");
        // The flag carries an environment VARIABLE NAME, stored verbatim;
        // the variable is read only when the command runs.
        assert_eq!(
            api_key_env.as_deref(),
            Some("PINVOU_TEST_DISCOVER_PARSE_KEY")
        );
        assert_eq!(preset, Some(ModelPreset::Anthropic));
        assert_eq!(wire, None);
        assert!(json);
    }

    #[test]
    fn discover_parse_maps_the_wire_flag() {
        let arguments = [
            "models".to_owned(),
            "discover".to_owned(),
            "--base-url".to_owned(),
            "http://127.0.0.1:8080".to_owned(),
            "--wire".to_owned(),
            "Kimi".to_owned(),
        ];
        let ModelsCommand::Discover { wire, .. } =
            parse(&arguments).expect("wire parsing is case-insensitive")
        else {
            panic!("parse must produce a Discover command");
        };
        assert_eq!(wire, Some(DiscoveryProtocol::OpenAiCompatible));
    }

    #[test]
    fn discover_parse_rejects_bad_usage() {
        // Missing --base-url: the usage block (flags + exit-code table)
        // rides along on the error, like the benchmark family's catch-all.
        let missing = parse(&["models".to_owned(), "discover".to_owned()])
            .expect_err("discover without --base-url is a usage error");
        assert_eq!(missing.exit_code(), ExitCode::Usage);
        assert!(
            missing.to_string().contains("--base-url")
                && missing.to_string().contains("exit codes: 0 listed"),
            "the error must carry the flag surface and the exit-code table: {missing}"
        );
        let unknown_wire = parse(&[
            "models".to_owned(),
            "discover".to_owned(),
            "--base-url".to_owned(),
            "http://127.0.0.1:11434".to_owned(),
            "--wire".to_owned(),
            "grpc".to_owned(),
        ])
        .expect_err("an unknown wire is a usage error naming the valid values");
        assert!(
            unknown_wire
                .to_string()
                .contains("anthropic, openai, kimi, responses")
        );
        let unknown_preset = parse(&[
            "models".to_owned(),
            "discover".to_owned(),
            "--base-url".to_owned(),
            "http://127.0.0.1:11434".to_owned(),
            "--preset".to_owned(),
            "mistral".to_owned(),
        ])
        .expect_err("an unknown preset reuses the shared preset table error");
        assert!(unknown_preset.to_string().contains("valid presets"));
        let stray = parse(&[
            "models".to_owned(),
            "discover".to_owned(),
            "--base-url".to_owned(),
            "http://127.0.0.1:11434".to_owned(),
            "sk-pasted-by-accident".to_owned(),
        ])
        .expect_err("a stray positional is refused without echoing it");
        assert!(
            !stray.to_string().contains("sk-pasted-by-accident"),
            "the refusal reports the count only, never the token: {stray}"
        );
        let flag_as_value = parse(&[
            "models".to_owned(),
            "discover".to_owned(),
            "--base-url".to_owned(),
            "http://127.0.0.1:11434".to_owned(),
            "--api-key-env".to_owned(),
            "--preset".to_owned(),
            "openai".to_owned(),
        ])
        .expect_err("a value flag cannot consume another flag");
        assert_eq!(flag_as_value.exit_code(), ExitCode::Usage);
    }

    /// The secret-discipline pin: the literal-key flag this subcommand
    /// shipped with for one round (`--api-key <key>`) must stay refused. A
    /// pasted secret on argv rides the shell history and the process list —
    /// exactly what the family-wide `--api-key-env` entry exists to prevent
    /// — so the literal flag is now an unknown option (usage, exit 2), and
    /// the refusal must not echo the pasted value. The single-token `=` form
    /// (`--api-key=sk-...`) carries the secret INSIDE the flag token, so the
    /// unknown-option refusal reports the flag name only.
    #[test]
    fn discover_parse_refuses_the_literal_api_key_flag() {
        let error = parse(&[
            "models".to_owned(),
            "discover".to_owned(),
            "--base-url".to_owned(),
            "http://127.0.0.1:11434".to_owned(),
            "--api-key".to_owned(),
            "sk-pasted-literal".to_owned(),
        ])
        .expect_err("the literal --api-key flag is no longer part of the surface");
        assert_eq!(error.exit_code(), ExitCode::Usage);
        let message = error.to_string();
        assert!(
            message.contains("unknown option --api-key"),
            "the refusal names the unknown flag: {message}"
        );
        assert!(
            !message.contains("sk-pasted-literal"),
            "the pasted value is never echoed: {message}"
        );
        // The `=` spelling lands on the same refusal with the same redaction:
        // the message carries the flag name, never the value after the `=`.
        let joined = parse(&[
            "models".to_owned(),
            "discover".to_owned(),
            "--base-url".to_owned(),
            "http://127.0.0.1:11434".to_owned(),
            "--api-key=sk-pasted-literal".to_owned(),
        ])
        .expect_err("the joined --api-key=<secret> form is the same unknown flag");
        assert_eq!(joined.exit_code(), ExitCode::Usage);
        let message = joined.to_string();
        assert!(
            message.contains("unknown option --api-key"),
            "the refusal names the flag without the = value: {message}"
        );
        assert!(
            !message.contains("sk-pasted-literal"),
            "the pasted value after the = is never echoed: {message}"
        );
    }

    /// The malformed-URL gate is argv-origin (usage, exit 2), the same
    /// classification `probe-local --url` applies; the error carries the
    /// discover usage block so the fix is one line away.
    #[test]
    fn discover_refuses_a_malformed_base_url_as_usage() {
        let error = discover(
            "not a url at all",
            None,
            None,
            None,
            false,
            OutputMode::Human,
        )
        .expect_err("a malformed base_url is a usage error");
        assert_eq!(error.exit_code(), ExitCode::Usage);
        assert!(error.to_string().contains("is not a valid url"));
        assert!(error.to_string().contains("exit codes: 0 listed"));
    }

    #[test]
    fn discover_tokens_format_as_decimal_k_and_m() {
        assert_eq!(format_tokens_km(0), "0");
        assert_eq!(format_tokens_km(999), "999");
        assert_eq!(format_tokens_km(1000), "1K");
        assert_eq!(format_tokens_km(1001), "1K");
        assert_eq!(format_tokens_km(8192), "8.2K");
        assert_eq!(format_tokens_km(128000), "128K");
        assert_eq!(format_tokens_km(131072), "131.1K");
        assert_eq!(format_tokens_km(999950), "1M", "a rounding carry steps up");
        assert_eq!(format_tokens_km(1000000), "1M");
        assert_eq!(format_tokens_km(1048576), "1M");
        assert_eq!(format_tokens_km(1234567), "1.2M");
        assert_eq!(format_tokens_km(999999999), "1G");
        assert_eq!(format_tokens_km(1000000000), "1G");
        assert_eq!(format_tokens_km(4000000000), "4G");
        assert_eq!(
            format_tokens_cell(None),
            "-",
            "an absent length prints as a dash"
        );
    }

    /// The classification ladder is the error contract scripts read: 401/403
    /// (Groq uses 403) → auth_required, 404/405 → unsupported, every other
    /// ≥400 → error with the status kept, 2xx → the caller keeps parsing.
    /// 3xx rows are in the SAME error bucket: the discovery client does not
    /// follow redirects, so a 302/307/308 arrives as a decided final status
    /// and files as plain `error` — never listed, never auth/unsupported.
    #[test]
    fn discover_status_classification_is_pinned() {
        use ListingStatus::*;
        for status in [401u16, 403] {
            let listing = discovery_status_listing(status).expect("401/403 decide");
            assert_eq!(listing.status, AuthRequired);
            assert_eq!(listing.http_status, Some(status));
            assert!(listing.models.is_empty());
        }
        for status in [404u16, 405] {
            let listing = discovery_status_listing(status).expect("404/405 decide");
            assert_eq!(listing.status, Unsupported);
            assert_eq!(listing.http_status, Some(status));
        }
        for status in [302u16, 307, 308, 400, 402, 408, 429, 500, 503] {
            let listing = discovery_status_listing(status).expect("other statuses decide");
            assert_eq!(listing.status, Error);
            assert_eq!(listing.http_status, Some(status));
            assert!(listing.models.is_empty(), "{status} carries no rows");
        }
        assert_eq!(discovery_status_listing(200), None, "2xx keeps parsing");
    }

    /// The transport class's ARM ORDER (round-4 review M1, the GUI
    /// `transport_class` mirror): timeout → dns → tls → connect → network.
    /// The tls chain scan must sit BEFORE `is_connect` because reqwest's
    /// `is_connect()` walks the source chain too and hyper-util files the
    /// TLS handshake under its Connect kind — a real certificate failure
    /// answers `is_connect() == true` and would never reach the tls arm if
    /// connect were consulted first. `reqwest::Error` has no public
    /// constructor, so the order is pinned through the flags+chain core
    /// ([`discovery_transport_class_from_flags`], the same testability seam
    /// the app's `transport_code_for` exists for) with synthetic chains —
    /// the same construction the app-side
    /// `tls_class_walks_source_chain_not_top_level_display` test uses.
    #[test]
    fn discovery_transport_class_orders_tls_before_connect() {
        #[derive(Debug)]
        struct Wrapper(&'static str);
        impl std::fmt::Display for Wrapper {
            fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.write_str(self.0)
            }
        }
        impl std::error::Error for Wrapper {}

        #[derive(Debug)]
        struct Chained {
            display: &'static str,
            source: Wrapper,
        }
        impl std::fmt::Display for Chained {
            fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.write_str(self.display)
            }
        }
        impl std::error::Error for Chained {
            fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
                Some(&self.source)
            }
        }

        // Real shape: the top level is reqwest's url-bearing Display (the
        // URL happens to carry "ssl"), the certificate fact lives in the
        // inner rustls text.
        let tls_chain = || Chained {
            display: "error sending request for url (https://ba-ssl-gw.example.com/v1/models)",
            source: Wrapper("certificate verify failed: self-signed certificate"),
        };
        assert_eq!(
            discovery_transport_class_from_flags(false, false, true, &tls_chain()),
            "tls",
            "a TLS-handshake failure that also answers is_connect() must classify tls"
        );
        // The structured flags still dominate the chain scan.
        assert_eq!(
            discovery_transport_class_from_flags(true, true, true, &tls_chain()),
            "timeout"
        );
        assert_eq!(
            discovery_transport_class_from_flags(false, true, false, &tls_chain()),
            "dns"
        );
        // A plain connect failure whose chain carries no certificate fact.
        assert_eq!(
            discovery_transport_class_from_flags(
                false,
                false,
                true,
                &Chained {
                    display: "error sending request for url (http://127.0.0.1:9/v1/models)",
                    source: Wrapper("connection refused"),
                }
            ),
            "connect"
        );
        // The top-level Display (URL text included) is never read: a URL
        // biased with tls/ssl words over a CLEAN chain (no certificate text
        // in any source level - the tls_chain() fixture's inner text would
        // legitimately answer tls) classifies by the flags alone.
        assert_eq!(
            discovery_transport_class_from_flags(
                false,
                false,
                false,
                &Chained {
                    display: "error sending request for url (https://ba-ssl-gw.example.com/v1/models)",
                    source: Wrapper("connection refused"),
                }
            ),
            "network",
            "no flags and no chain fact: the ssl-looking URL must not bias the class"
        );
    }

    /// The `server_kind` strings discover emits speak the GUI's kind
    /// vocabulary (`local_server_kind_str`, the same table monitor speaks),
    /// not the detector's internal spellings: LM Studio reports as
    /// `lm_studio`, the probe-local honesty sentinels read as `generic`,
    /// and the kinds that already match — Tachyon included, which the CLI's
    /// `/v1/models` owned_by probe detects exactly like the GUI's — pass
    /// through unchanged.
    #[test]
    fn discover_server_kind_speaks_the_gui_vocabulary() {
        assert_eq!(discovery_server_kind_str("lmstudio"), "lm_studio");
        assert_eq!(discovery_server_kind_str("tachyon"), "tachyon");
        for passthrough in [
            "vllm",
            "ollama",
            "sglang",
            "llamacpp",
            "koboldcpp",
            "lmdeploy",
            "dockermodelrunner",
            "generic",
        ] {
            assert_eq!(
                discovery_server_kind_str(passthrough),
                passthrough,
                "{passthrough} is already the GUI spelling"
            );
        }
        assert_eq!(
            discovery_server_kind_str(LOCAL_KIND_UNKNOWN_AUTHENTICATED),
            "generic",
            "absence-of-a-classification reads as generic, the GUI table's answer"
        );
        assert_eq!(
            discovery_server_kind_str(LOCAL_KIND_PROBE_FAILED),
            "generic"
        );
    }

    /// Constant pins mirroring the GUI discovery ladder's own pins: the 8
    /// MiB listing body cap (its `LISTING_BODY_CAP_BYTES`), the 20s Ollama
    /// show sweep budget (its `OLLAMA_SHOW_BUDGET`) and the native lanes'
    /// 2000-entry total cap (its same-wave `NATIVE_LISTING_CAP`) must not
    /// drift silently out of parity.
    #[test]
    fn discover_bounds_match_the_gui_ladder() {
        assert_eq!(DISCOVER_BODY_CAP_BYTES, 8 * 1024 * 1024);
        assert_eq!(DISCOVER_OLLAMA_SHOW_BUDGET, Duration::from_secs(20));
        assert_eq!(DISCOVER_NATIVE_LISTING_CAP, 2000);
    }

    /// Entry parsing normalizes the THREE context spellings (tightest wins —
    /// the same only-tighten doctrine as the output side) and the three
    /// output shapes including OpenRouter's `top_provider`; non-positive,
    /// out-of-range and non-numeric values read as undeclared, and an entry
    /// without an id is not a model. `max_context_length` is not one of the
    /// spellings: LM Studio's capability ceiling is refused, alone (no
    /// declared context) and against a tighter effective window alike.
    #[test]
    fn discover_openai_entry_parses_lengths_tightest_first() {
        let entry = serde_json::json!({
            "id": " m1 ",
            "max_model_len": 4096,
            "context_length": 8192,
            "context_window": 9999999999u64,
            "max_context_length": 16384,
            "max_output_tokens": 4096,
            "max_completion_tokens": 8192,
            "top_provider": { "max_completion_tokens": 2048 },
        });
        let model = discovery_openai_entry(&entry).expect("a well-formed entry parses");
        assert_eq!(model.id, "m1", "the id is trimmed");
        assert_eq!(
            model.context_window_tokens,
            Some(4096),
            "the tightest context spelling wins; out-of-range reads undeclared"
        );
        assert_eq!(model.context_from, Some(ModelFactSource::Endpoint));
        assert_eq!(
            model.max_output_tokens,
            Some(2048),
            "the tightest output shape (OpenRouter top_provider) wins"
        );
        assert_eq!(model.output_from, Some(ModelFactSource::Endpoint));
        assert_eq!(model.loaded, None);
        assert_eq!(model.title, None);
        // The capability ceiling never speaks for the entry: alone it is an
        // undeclared context (the compat lane's counterpart of the
        // connection-test lane's cap-alias refusal), and beside an effective
        // window it is never adopted — not even as the looser alternative.
        let cap_only = discovery_openai_entry(&serde_json::json!({
            "id": "m2",
            "max_context_length": 16384,
        }))
        .expect("an id-only entry parses");
        assert_eq!(
            cap_only.context_window_tokens, None,
            "a capability ceiling alone is not a served window"
        );
        assert_eq!(cap_only.context_from, None, "no length, no source");
        let mixed = discovery_openai_entry(&serde_json::json!({
            "id": "m3",
            "max_model_len": 8192,
            "max_context_length": 131072,
        }))
        .expect("an effective-window entry parses");
        assert_eq!(
            mixed.context_window_tokens,
            Some(8192),
            "the effective window wins; the capability ceiling is never adopted"
        );
        // Zero / negative / non-numeric values never fabricate a length.
        let lying = serde_json::json!({
            "id": "m4",
            "max_model_len": 0,
            "context_length": -8192,
            "context_window": "huge",
            "max_output_tokens": 1.5,
        });
        let model = discovery_openai_entry(&lying).expect("an id-only entry parses");
        assert_eq!(model.context_window_tokens, None);
        assert_eq!(model.max_output_tokens, None);
        assert_eq!(model.context_from, None, "no length, no source");
        // A bare array entry with an empty id is not a model.
        assert_eq!(
            discovery_openai_entry(&serde_json::json!({"id": "   "})),
            None
        );
    }

    /// Spec §2.10-11 mirror: the 2000-entry cap truncates and flags; exactly
    /// 2000 entries stay unflagged; the bare-array (Together) shape and the
    /// `{data}` shape parse identically; an unrecognized shape is None
    /// (→ unsupported), an EMPTY array is a legal listed answer.
    #[test]
    fn discover_openai_body_cap_and_shapes_are_pinned() {
        let bare = serde_json::json!([{ "id": "a" }, { "id": "b" }]);
        let (models, truncated) = discovery_openai_models(&bare).expect("a bare array parses");
        assert_eq!(models.len(), 2);
        assert!(!truncated);
        let envelope = serde_json::json!({ "data": [{ "id": "a" }, { "id": "b" }] });
        let (models, _) = discovery_openai_models(&envelope).expect("the data envelope parses");
        assert_eq!(models.len(), 2);
        let empty = serde_json::json!({ "data": [] });
        let (models, truncated) = discovery_openai_models(&empty).expect("empty parses");
        assert!(
            models.is_empty() && !truncated,
            "an empty list is a legal listed answer"
        );
        for shape in [serde_json::json!({"models": []}), serde_json::json!(42)] {
            assert_eq!(
                discovery_openai_models(&shape),
                None,
                "a shape that is neither the envelope nor a bare array is unrecognized"
            );
        }
        let cap = serde_json::json!({
            "data": (0..2001).map(|index| serde_json::json!({"id": format!("m{index}")})).collect::<Vec<_>>()
        });
        let (models, truncated) = discovery_openai_models(&cap).expect("the capped body parses");
        assert_eq!(models.len(), 2000);
        assert!(truncated, "2001 entries must flag the truncation");
        let exact = serde_json::json!({
            "data": (0..2000).map(|index| serde_json::json!({"id": format!("m{index}")})).collect::<Vec<_>>()
        });
        let (models, truncated) = discovery_openai_models(&exact).expect("the exact body parses");
        assert_eq!(models.len(), 2000);
        assert!(!truncated, "exactly 2000 entries do not flag");
    }

    #[test]
    fn discover_anthropic_page_parses_facts_and_cursor() {
        let page = serde_json::json!({
            "data": [
                {
                    "id": "claude-a",
                    "display_name": "Claude A",
                    "max_input_tokens": 200000,
                    "max_tokens": 8192,
                },
                { "id": "claude-b", "max_input_tokens": 0 },
            ],
            "has_more": true,
        });
        let (models, has_more, after_id) =
            discovery_anthropic_page(&page).expect("a well-formed page parses");
        assert_eq!(models.len(), 2);
        assert_eq!(models[0].id, "claude-a");
        assert_eq!(models[0].context_window_tokens, Some(200000));
        assert_eq!(models[0].max_output_tokens, Some(8192));
        assert_eq!(models[0].title.as_deref(), Some("Claude A"));
        assert_eq!(
            models[1].context_window_tokens, None,
            "a non-positive length reads undeclared"
        );
        assert_eq!(has_more, Some(true));
        assert_eq!(
            after_id.as_deref(),
            Some("claude-b"),
            "the cursor is the page's last id"
        );
        let missing_cursor = serde_json::json!({ "data": [], "has_more": true });
        let (_, has_more, after_id) =
            discovery_anthropic_page(&missing_cursor).expect("an empty page parses");
        assert_eq!(has_more, Some(true));
        assert!(after_id.is_none(), "no entries means no cursor");
        assert_eq!(discovery_anthropic_page(&serde_json::json!({})), None);
    }

    #[test]
    fn discover_gemini_page_filters_generation_methods() {
        let page = serde_json::json!({
            "models": [
                {
                    "name": "models/gemini-x",
                    "supportedGenerationMethods": ["generateContent", "bidi"],
                    "inputTokenLimit": 1000000,
                    "outputTokenLimit": 8192,
                    "displayName": "Gemini X",
                },
                {
                    "name": "models/embed-thing",
                    "supportedGenerationMethods": ["embedContent"],
                },
                { "name": "models/no-methods" },
                {
                    "name": "models/case-variant",
                    "supportedGenerationMethods": ["GenerateContent"],
                },
            ],
            "nextPageToken": "tok-1",
        });
        let (models, next) = discovery_gemini_page(&page).expect("a well-formed page parses");
        let ids: Vec<&str> = models.iter().map(|model| model.id.as_str()).collect();
        // Round-3 review minor: an entry WITHOUT the field is KEPT (a
        // gateway omitting it must not filter the listing to zero rows);
        // only an explicit list without generateContent filters.
        assert_eq!(
            ids,
            ["gemini-x", "no-methods", "case-variant"],
            "generateContent-capable and missing-field entries stay (case-insensitive), with the models/ prefix stripped"
        );
        assert_eq!(models[0].context_window_tokens, Some(1000000));
        assert_eq!(models[0].max_output_tokens, Some(8192));
        assert_eq!(models[0].title.as_deref(), Some("Gemini X"));
        assert_eq!(next.as_deref(), Some("tok-1"));
        let last = serde_json::json!({ "models": [] });
        let (models, next) = discovery_gemini_page(&last).expect("an empty page parses");
        assert!(models.is_empty() && next.is_none());
        assert_eq!(discovery_gemini_page(&serde_json::json!({})), None);
    }

    /// LM Studio's capability cap (`max_context_length`) is the same fact
    /// class refused for Ollama's GGUF training window: only a LOADED
    /// entry's `loaded_context_length` is the served window.
    #[test]
    fn discover_lmstudio_v0_reads_loaded_context_only() {
        let value = serde_json::json!({
            "data": [
                {
                    "id": "loaded-model",
                    "state": "loaded",
                    "loaded_context_length": 12918,
                    "max_context_length": 131072,
                },
                {
                    "id": "cold-model",
                    "state": "not-loaded",
                    "max_context_length": 4096,
                },
                { "id": "legacy", "state": "weird-state" },
            ]
        });
        let models = discovery_lmstudio_v0_models(&value).expect("a well-formed v0 body parses");
        assert_eq!(models.len(), 3);
        assert_eq!(
            models[0].context_window_tokens,
            Some(12918),
            "the served window of a loaded entry"
        );
        assert_eq!(models[0].loaded, Some(true));
        assert_eq!(
            models[1].context_window_tokens, None,
            "the capability cap of a cold entry must NOT be adopted"
        );
        assert_eq!(models[1].loaded, Some(false));
        assert_eq!(
            models[2].loaded,
            Some(false),
            "any recognized-but-not-loaded state reads not-loaded, mirroring the GUI parser"
        );
        assert_eq!(
            discovery_lmstudio_v0_models(&serde_json::json!({"data": []})),
            None
        );
        assert_eq!(discovery_lmstudio_v0_models(&serde_json::json!({})), None);
    }

    /// Ollama facts: `/api/ps` carries the loaded set and effective contexts
    /// under both name spellings; `/api/show` contributes ONLY the Modelfile
    /// `num_ctx` — the GGUF training window (`model_info.<arch>.
    /// context_length`) is deliberately not adopted (the GUI probes refuse
    /// it for the same over-reporting reason).
    #[test]
    fn discover_ollama_fact_parsers_are_pinned() {
        let ps = serde_json::json!({
            "models": [
                { "name": "llama3:latest", "context_length": 8192 },
                { "model": "qwen2:7b", "context_length": 0 },
            ]
        });
        let names = discovery_ollama_ps_names(&ps);
        assert!(names.contains("llama3:latest") && names.contains("qwen2:7b"));
        let contexts = discovery_ollama_ps_contexts(&ps);
        assert_eq!(contexts.get("llama3:latest"), Some(&8192));
        assert_eq!(
            contexts.get("qwen2:7b"),
            None,
            "a non-positive context reads undeclared"
        );
        assert!(discovery_ollama_ps_names(&serde_json::json!({})).is_empty());
        let tags = serde_json::json!({
            "models": [ { "name": "b" }, { "name": "a" }, { "name": "b" }, { "name": "  " } ]
        });
        assert_eq!(
            discovery_ollama_tag_names(&tags).as_deref(),
            Some(&["b".to_owned(), "a".to_owned()][..]),
            "ordered, deduped, blank names dropped"
        );
        assert_eq!(discovery_ollama_tag_names(&serde_json::json!({})), None);
        let show = serde_json::json!({
            "parameters": "temperature 0.7\nnum_ctx 4096\nstop <|eot|>",
            "model_info": { "llama.context_length": 131072 },
        });
        assert_eq!(
            discovery_ollama_show_context(&show),
            Some(4096),
            "the declared num_ctx wins; the GGUF training cap is refused"
        );
        let undeclared = serde_json::json!({
            "parameters": "temperature 0.7",
            "model_info": { "llama.context_length": 131072 },
        });
        assert_eq!(
            discovery_ollama_show_context(&undeclared),
            None,
            "no num_ctx declaration means no window fact"
        );
        let malformed = serde_json::json!({ "parameters": "num_ctx zero\nnum_ctx 8192" });
        assert_eq!(
            discovery_ollama_show_context(&malformed),
            None,
            "a malformed declaration cannot be overruled by a later line"
        );
    }

    // --- discovery HTTP lanes (loopback mock) ---

    /// One captured request's facts for assertions.
    #[derive(Default)]
    struct DiscoverMockLog {
        hits: std::sync::Mutex<std::collections::HashMap<String, usize>>,
        headers: std::sync::Mutex<std::collections::HashMap<String, Vec<(String, String)>>>,
        queries: std::sync::Mutex<std::collections::HashMap<String, Vec<String>>>,
    }

    impl DiscoverMockLog {
        fn hits_for(&self, path: &str) -> usize {
            self.hits
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .get(path)
                .copied()
                .unwrap_or(0)
        }

        fn header_values(&self, path: &str, name: &str) -> Vec<String> {
            self.headers
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .get(path)
                .map(|pairs| {
                    pairs
                        .iter()
                        .filter(|(header, _)| header.eq_ignore_ascii_case(name))
                        .map(|(_, value)| value.clone())
                        .collect()
                })
                .unwrap_or_default()
        }

        fn queries_for(&self, path: &str) -> Vec<String> {
            self.queries
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .get(path)
                .cloned()
                .unwrap_or_default()
        }
    }

    /// The discovery lanes' std-only loopback mock. `routes` maps a request
    /// PATH (query stripped for matching) to a SEQUENCE of `(status, body)`
    /// answers, consumed in order — a two-page ladder feeds the same path
    /// twice. Unrouted paths answer `404 {}`. All request headers and query
    /// strings are recorded for assertions.
    fn spawn_discover_mock(
        routes: &[(&str, Vec<(u16, &str)>)],
    ) -> (String, std::sync::Arc<DiscoverMockLog>) {
        use std::io::Read as _;
        use std::sync::Arc;

        let listener =
            std::net::TcpListener::bind("127.0.0.1:0").expect("bind discover mock listener");
        let addr = listener.local_addr().expect("discover mock listener addr");
        let mut queues: std::collections::HashMap<
            String,
            std::collections::VecDeque<(u16, String)>,
        > = std::collections::HashMap::new();
        for (path, answers) in routes {
            queues.insert(
                (*path).to_owned(),
                answers.iter().map(|(s, b)| (*s, (*b).to_owned())).collect(),
            );
        }
        let log = Arc::new(DiscoverMockLog::default());
        let log_thread = log.clone();
        std::thread::spawn(move || {
            // Generous bound: the local short-circuit fans out the candidate
            // probes before the ladder itself runs, and the ollama show-cap
            // test issues ~60 requests on purpose.
            for stream in listener.incoming().take(200) {
                let Ok(mut stream) = stream else { continue };
                let mut buf = Vec::new();
                let mut chunk = [0u8; 8192];
                loop {
                    match stream.read(&mut chunk) {
                        Ok(0) | Err(_) => break,
                        Ok(n) => buf.extend_from_slice(&chunk[..n]),
                    }
                    if buf.windows(4).any(|window| window == b"\r\n\r\n") {
                        break;
                    }
                }
                let request = String::from_utf8_lossy(&buf).into_owned();
                let mut lines = request.split("\r\n");
                let target = lines
                    .next()
                    .unwrap_or("")
                    .split_whitespace()
                    .nth(1)
                    .unwrap_or("")
                    .to_owned();
                let (path, query) = match target.split_once('?') {
                    Some((path, query)) => (path.to_owned(), Some(query.to_owned())),
                    None => (target.clone(), None),
                };
                // Drain the declared body (the Ollama /api/show POSTs):
                // answering before the client wrote its body would make the
                // client's write fail mid-flight and poison the request.
                let header_end = request
                    .find("\r\n\r\n")
                    .map(|index| index + 4)
                    .unwrap_or(buf.len());
                let content_length = request.split("\r\n").skip(1).find_map(|line| {
                    line.split_once(':')
                        .filter(|(name, _)| name.trim().eq_ignore_ascii_case("content-length"))
                });
                if let Some((_, value)) = content_length
                    && let Ok(length) = value.trim().parse::<usize>()
                {
                    let mut have = buf.len().saturating_sub(header_end);
                    while have < length {
                        match stream.read(&mut chunk) {
                            Ok(0) | Err(_) => break,
                            Ok(n) => {
                                buf.extend_from_slice(&chunk[..n]);
                                have += n;
                            }
                        }
                    }
                }
                {
                    let mut hits = log_thread.hits.lock().unwrap_or_else(|p| p.into_inner());
                    *hits.entry(path.clone()).or_insert(0) += 1;
                }
                {
                    let mut headers = log_thread.headers.lock().unwrap_or_else(|p| p.into_inner());
                    headers.entry(path.clone()).or_default().extend(
                        request
                            .split("\r\n")
                            .skip(1)
                            .take_while(|line| !line.is_empty())
                            .filter_map(|line| line.split_once(':'))
                            .map(|(name, value)| (name.trim().to_owned(), value.trim().to_owned())),
                    );
                }
                if let Some(query) = query {
                    let mut queries = log_thread.queries.lock().unwrap_or_else(|p| p.into_inner());
                    queries.entry(path.clone()).or_default().push(query);
                }
                let (status, body) = queues
                    .get_mut(&path)
                    .and_then(|queue| queue.pop_front())
                    .unwrap_or((404, "{}".to_owned()));
                let response = format!(
                    "HTTP/1.1 {status}\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = std::io::Write::write_all(&mut stream, response.as_bytes());
            }
        });
        (format!("http://{addr}"), log)
    }

    /// The truncated-body mock: ONE route (everything else 404s, so the
    /// local short-circuit's candidate probes all miss) answered with a 200
    /// whose Content-Length promises far more bytes than are actually
    /// written, then the connection closes — the mid-stream transport break
    /// a proxy/VPN cut produces, which the ladder must classify as a
    /// retryable transport error, never as "unsupported". Every request to
    /// the route gets the same truncated answer (the candidate round and
    /// the ladder each hit it). Same log type as [`spawn_discover_mock`].
    fn spawn_discover_truncated_mock(path: &str) -> (String, std::sync::Arc<DiscoverMockLog>) {
        use std::io::Read as _;
        use std::sync::Arc;

        let listener =
            std::net::TcpListener::bind("127.0.0.1:0").expect("bind truncated mock listener");
        let addr = listener.local_addr().expect("truncated mock listener addr");
        let route = path.to_owned();
        let log = Arc::new(DiscoverMockLog::default());
        let log_thread = log.clone();
        std::thread::spawn(move || {
            for stream in listener.incoming().take(50) {
                let Ok(mut stream) = stream else { continue };
                let mut buf = Vec::new();
                let mut chunk = [0u8; 8192];
                loop {
                    match stream.read(&mut chunk) {
                        Ok(0) | Err(_) => break,
                        Ok(n) => buf.extend_from_slice(&chunk[..n]),
                    }
                    if buf.windows(4).any(|window| window == b"\r\n\r\n") {
                        break;
                    }
                }
                let request = String::from_utf8_lossy(&buf).into_owned();
                let target = request
                    .split("\r\n")
                    .next()
                    .unwrap_or("")
                    .split_whitespace()
                    .nth(1)
                    .unwrap_or("")
                    .to_owned();
                let path = target.split('?').next().unwrap_or("").to_owned();
                {
                    let mut hits = log_thread.hits.lock().unwrap_or_else(|p| p.into_inner());
                    *hits.entry(path.clone()).or_insert(0) += 1;
                }
                if path != route {
                    let _ = std::io::Write::write_all(
                        &mut stream,
                        b"HTTP/1.1 404\r\ncontent-length: 2\r\nconnection: close\r\n\r\n{}",
                    );
                    continue;
                }
                // The promised body is an order of magnitude larger than the
                // written prefix: the client sees headers for a 200 JSON
                // answer, then the stream dies under it.
                let body = r#"{"data":[{"id":"partial-model"}]}"#;
                let response = format!(
                    "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: 4096\r\nconnection: close\r\n\r\n{body}"
                );
                let _ = std::io::Write::write_all(&mut stream, response.as_bytes());
                let _ = std::io::Write::flush(&mut stream);
                // Drop closes the socket with the promised bytes unsent: the
                // mid-stream break under test.
            }
        });
        (format!("http://{addr}"), log)
    }

    /// Every mock-driven ladder test walks the local short-circuit (a
    /// loopback address cannot help being local), so the candidates' seven
    /// signature probes must MISS cleanly: a convenience builder producing
    /// the all-miss route set plus the interesting paths.
    fn discover_routes(
        extra: &[(&'static str, Vec<(u16, &'static str)>)],
    ) -> Vec<(&'static str, Vec<(u16, &'static str)>)> {
        let mut routes: Vec<(&'static str, Vec<(u16, &'static str)>)> = [
            "/api/tags",
            "/api/v0/models",
            "/api/extra/version",
            "/props",
            "/get_server_info",
            "/v1/models",
            "/models",
        ]
        .map(|path| (path, vec![(404u16, "{}")]))
        .into_iter()
        .collect();
        for (path, answers) in extra {
            if let Some(route) = routes.iter_mut().find(|(candidate, _)| candidate == path) {
                route.1 = answers.clone();
            } else {
                routes.push((path, answers.clone()));
            }
        }
        routes
    }

    /// The OpenAI-compatible ladder over a `{data}` envelope: the candidate
    /// round consumes one body (the `/v1/models` 404 fallback), the listing
    /// ladder the second; lengths land endpoint-sourced and the short-circuit
    /// reports the all-miss kind as `generic`. The credential enters through
    /// `--api-key-env` — the mock lanes set the variable and call the real
    /// `discover()` lane, so the env-var entry is exercised end to end (the
    /// LM Studio ladder tests below are the exception: they hand a fixture
    /// key directly to `run_endpoint_discovery` because their subject is
    /// the keyed-ladder route, not the credential entry).
    #[test]
    fn discover_openai_envelope_lists_endpoint_sourced_facts() {
        let body = r#"{"data":[
            {"id":"glm-4.7","max_model_len":131072,"max_completion_tokens":8192},
            {"id":"no-facts"}
        ]}"#;
        let (base, log) = spawn_discover_mock(&discover_routes(&[(
            "/models",
            vec![(200u16, body), (200, body)],
        )]));
        let _env_lock = ENV_LOCK.lock().unwrap_or_else(|p| p.into_inner());
        let _key = TempEnv::set("PINVOU_TEST_DISCOVER_ROUTE_KEY", " route-key ");
        let outcome = discover(
            &base,
            Some("PINVOU_TEST_DISCOVER_ROUTE_KEY"),
            None,
            Some(DiscoveryProtocol::OpenAiCompatible),
            true,
            OutputMode::Human,
        )
        .expect("a completed discovery is a result, not a command failure");
        assert_eq!(outcome.exit_code, ExitCode::Success);
        let listing: serde_json::Value =
            serde_json::from_str(&outcome.stdout).expect("single-line json");
        assert_eq!(listing["status"], "listed");
        assert_eq!(
            listing["server_kind"], "generic",
            "an all-miss short-circuit round is generic"
        );
        assert_eq!(listing["truncated"], false);
        assert_eq!(
            listing["http_status"],
            serde_json::Value::Null,
            "a listed answer carries no http_status, exactly like the GUI's assembly"
        );
        assert_eq!(listing["models"].as_array().expect("models array").len(), 2);
        assert_eq!(listing["models"][0]["id"], "glm-4.7");
        assert_eq!(listing["models"][0]["context_window_tokens"], 131072);
        assert_eq!(listing["models"][0]["max_output_tokens"], 8192);
        assert_eq!(listing["models"][0]["context_from"], "endpoint");
        assert_eq!(
            listing["models"][1]["context_window_tokens"],
            serde_json::Value::Null,
            "no fabricated lengths"
        );
        // The ladder request must carry the same-origin bearer credential.
        // The path was requested twice (candidate fallback + ladder); every
        // request must carry the same-origin trimmed bearer — the padding on
        // the environment value is trimmed by the ladder, not read verbatim.
        let bearers = log.header_values("/models", "authorization");
        assert!(
            bearers.len() == 2 && bearers.iter().all(|value| value == "Bearer route-key"),
            "the trimmed key goes out as the bearer on every request: {bearers:?}"
        );
    }

    /// The Together bare-array shape: identical listing through the same
    /// ladder, no envelope required.
    #[test]
    fn discover_openai_accepts_the_bare_array_shape() {
        let body = r#"[{"id":"together-model","context_length":32768,"max_output_tokens":4096}]"#;
        let (base, _log) = spawn_discover_mock(&discover_routes(&[(
            "/models",
            vec![(200u16, body), (200, body)],
        )]));
        let listing = run_endpoint_discovery(&base, None, DiscoveryProtocol::OpenAiCompatible);
        assert_eq!(listing.status, ListingStatus::Listed);
        assert_eq!(listing.models.len(), 1);
        assert_eq!(listing.models[0].context_window_tokens, Some(32768));
    }

    /// The error ladder, end to end through the mock: 401 → auth_required
    /// (and no retry on other paths), 404 → unsupported, 500 → error, and a
    /// 200 HTML interstitial → unsupported with the status kept.
    #[test]
    fn discover_openai_error_ladder_is_pinned() {
        for (status, expected, name) in [
            (401u16, ListingStatus::AuthRequired, "auth"),
            (403, ListingStatus::AuthRequired, "auth-403"),
            (404, ListingStatus::Unsupported, "unsupported-404"),
            (405, ListingStatus::Unsupported, "unsupported-405"),
            (500, ListingStatus::Error, "error-500"),
        ] {
            let body = "{}";
            // Round-3 review M4b: a bare LOCAL base now retries
            // `{base}/v1/models` on 404/405 (the GUI `ladder_openai_local`
            // mirror), so the raw status rows drive a `/v1`-suffixed base
            // where the ladder answers `/v1/models` directly and no retry
            // applies. The retry itself is pinned by
            // `discover_bare_local_base_retries_v1_models`.
            let v1_base = matches!(status, 404 | 405);
            let (base, _log) = spawn_discover_mock(&discover_routes(&[(
                if v1_base { "/v1/models" } else { "/models" },
                vec![(status, body), (status, body)],
            )]));
            let driven = if v1_base { format!("{base}/v1") } else { base };
            let listing =
                run_endpoint_discovery(&driven, None, DiscoveryProtocol::OpenAiCompatible);
            assert_eq!(listing.status, expected, "{name}");
            assert_eq!(listing.http_status, Some(status), "{name}");
            assert!(
                listing.models.is_empty(),
                "{name}: failures carry no half data"
            );
        }
        let (base, _log) = spawn_discover_mock(&discover_routes(&[(
            "/models",
            vec![
                (200u16, "<html>please log in to the wifi</html>"),
                (200, "<html>"),
            ],
        )]));
        let listing = run_endpoint_discovery(&base, None, DiscoveryProtocol::OpenAiCompatible);
        assert_eq!(listing.status, ListingStatus::Unsupported);
        assert_eq!(
            listing.http_status,
            Some(200),
            "a 2xx non-JSON body keeps its status in the unsupported row"
        );
    }

    /// Redirects are NOT followed: the discovery client pins
    /// `Policy::none()` because reqwest strips only the Authorization/Cookie
    /// family on a host-or-port change, so a followed 302 would carry
    /// `x-api-key` / `x-goog-api-key` to a host the user never named. The
    /// 3xx response therefore arrives as the final status and files under
    /// plain `error` — never a second hop, never a listed/auth/unsupported
    /// reading of whatever the redirect target would have answered. The
    /// 302 carries a real `location` header: a bare 302 without one is
    /// terminal under reqwest's default follow policy too, so a no-follow
    /// pin fed by that shape never bites (round-5 mutation: deleting
    /// `Policy::none()` kept the old queue-mock test green while the same
    /// mutation turned the `models test` pin red). This mock makes the
    /// second hop real — under the mutation the follow lands on
    /// `/elsewhere` and the final row reads `unsupported(404)`; with the
    /// policy in place neither hop happens.
    #[test]
    fn discover_redirect_is_not_followed_and_classifies_as_error() {
        let (base, log) = spawn_discover_redirect_mock();
        let listing = run_endpoint_discovery(&base, None, DiscoveryProtocol::OpenAiCompatible);
        assert_eq!(listing.status, ListingStatus::Error);
        assert_eq!(listing.http_status, Some(302), "the 3xx status is kept");
        assert_eq!(listing.transport, None, "a decided status is not transport");
        assert!(listing.models.is_empty(), "failures carry no half data");
        assert_eq!(
            log.hits_for("/models"),
            2,
            "candidate fallback + ladder, each answered once — no third hop"
        );
        assert_eq!(
            log.hits_for("/elsewhere"),
            0,
            "the location target must never be requested"
        );
    }

    /// The mid-stream classification, end to end on the real `discover()`
    /// lane: a 200 whose headers promise a body the connection then cuts
    /// short (proxy/VPN kill) is a TRANSPORT fact — the row is `error` with
    /// transport `network` and the status kept, exit 1, exactly the GUI
    /// ladder's BrokenBody terminal. Classifying it `unsupported` would pin
    /// a retryable failure as "the endpoint does not speak discovery" — the
    /// misclassification this lane used to make.
    #[test]
    fn discover_midstream_body_break_classifies_as_transport_error() {
        let (base, log) = spawn_discover_truncated_mock("/models");
        let _env_lock = ENV_LOCK.lock().unwrap_or_else(|p| p.into_inner());
        let _key = TempEnv::set("PINVOU_TEST_DISCOVER_MIDSTREAM_KEY", "midstream-key");
        let outcome = discover(
            &base,
            Some("PINVOU_TEST_DISCOVER_MIDSTREAM_KEY"),
            None,
            Some(DiscoveryProtocol::OpenAiCompatible),
            true,
            OutputMode::Human,
        )
        .expect("a completed discovery is a result, not a command failure");
        assert_eq!(
            outcome.exit_code,
            ExitCode::Failed,
            "a broken body is an error, not a listing: {}",
            outcome.stdout
        );
        let listing: serde_json::Value =
            serde_json::from_str(&outcome.stdout).expect("single-line json");
        assert_eq!(listing["status"], "error");
        assert_eq!(
            listing["transport"], "network",
            "a mid-stream body break is a transport fact, the GUI's own spelling"
        );
        assert_eq!(
            listing["http_status"], 200,
            "the endpoint DID answer; its status stays on the row"
        );
        assert!(
            listing["models"]
                .as_array()
                .expect("models array")
                .is_empty(),
            "failures carry no half data"
        );
        assert_eq!(
            log.hits_for("/models"),
            2,
            "candidate fallback + ladder, each cut short once"
        );
    }

    /// The mid-body TIMEOUT split, end to end (round-3 review minor's CLI
    /// half, still unpinned as of round 5): headers arrive, the body then
    /// STALLS — the client deadline fires mid-read and the row is `error`
    /// with transport `timeout` (retryable), never the fallback `network`.
    /// No status survives (the response never completed), unlike the cut
    /// short above. Writing this test EXPOSED a real bug: the split was
    /// unreachable in practice — the blocking reader's deadline error is
    /// an opaque hyper-util timeout (kind Other, downcast-free) that the
    /// reqwest::Error-only classifier never matched, so every real stall
    /// read as a plain network cut and the round-3 arm existed only for
    /// synthetic errors; `body_read_is_timeout` now matches the canonical
    /// timeout phrase by exact Display equality. Mutation: reverting the
    /// classifier arm turns this test red (network vs timeout). Costs one
    /// real client-timeout window (~8s): the discovery client is a fixed
    /// 8s singleton with no per-test timeout seam, so the wiring can only
    /// be pinned against the real deadline.
    #[test]
    fn discover_mid_body_stall_classifies_as_timeout() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind stalled listener");
        let addr = listener.local_addr().unwrap();
        let server = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().expect("accept probe connection");
            let mut buf = [0u8; 1024];
            let _ = std::io::Read::read(&mut stream, &mut buf);
            // Half a 200 answer: content-length promises far more than the
            // bytes written, then the stream HOLDS (no close) — the body
            // read can only end at the client timeout.
            let _ = std::io::Write::write_all(
                &mut stream,
                b"HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: 512\r\nconnection: close\r\n\r\n",
            );
            let _ = std::io::Write::write_all(&mut stream, br#"{"data":[{"id":"partial""#);
            // Hold past the client timeout; the drop afterwards closes the
            // socket and the thread without leaking either.
            std::thread::sleep(Duration::from_secs(12));
        });
        // The anthropic protocol takes no local short-circuit: the ladder
        // dials the bare listener directly, one request.
        let listing = run_endpoint_discovery(
            &format!("http://{addr}/"),
            None,
            DiscoveryProtocol::Anthropic,
        );
        assert_eq!(listing.status, ListingStatus::Error);
        assert_eq!(
            listing.http_status, None,
            "a timeout is not an HTTP-status failure — the response never completed"
        );
        assert_eq!(listing.transport.as_deref(), Some("timeout"));
        assert!(listing.models.is_empty(), "failures carry no half data");
        server.join().expect("stall thread joins");
    }

    /// The Tachyon arm, end to end on the discover lane: a server whose
    /// `/get_server_info` carries the version field SGLang's loose signature
    /// matches (the shape every new Tachyon package exposes) but whose
    /// `/v1/models` entries self-report `owned_by: "tachyon"` must classify
    /// `tachyon` — owned_by is the stronger identity evidence, so the arm
    /// sits BEFORE the sglang arm, the GUI's own ordering. Without that arm
    /// this exact server reads `sglang`, which is the misclassification the
    /// GUI fixed and this pin mirrors.
    #[test]
    fn discover_detects_tachyon_owned_by_before_the_sglang_signature() {
        let models = r#"{"object":"list","data":[{"id":"qwen3.8","owned_by":"tachyon"}]}"#;
        let (base, log) = spawn_discover_mock(&discover_routes(&[
            (
                "/get_server_info",
                vec![(200u16, r#"{"version":"88251e38","model_path":"qwen3.8"}"#)],
            ),
            ("/v1/models", vec![(200u16, models)]),
            ("/models", vec![(200u16, models)]),
        ]));
        let listing = run_endpoint_discovery(&base, None, DiscoveryProtocol::OpenAiCompatible);
        assert_eq!(listing.status, ListingStatus::Listed);
        assert_eq!(
            listing.server_kind,
            Some("tachyon"),
            "owned_by tachyon beats the /get_server_info shape sglang's loose signature also \
             matches"
        );
        assert_eq!(listing.models.len(), 1);
        assert_eq!(listing.models[0].id, "qwen3.8");
        assert_eq!(
            log.hits_for("/get_server_info"),
            1,
            "the candidate round's sglang probe"
        );
        assert_eq!(
            log.hits_for("/v1/models"),
            1,
            "the candidate round's owned_by fetch"
        );
        assert_eq!(log.hits_for("/models"), 1, "the ladder's compat fetch");
    }

    /// The anthropic ladder's pagination and its round-4 (M6) host-split
    /// auth, plus the same facts the original test pinned: the two-page
    /// `has_more` + `after_id` pagination and `max_input_tokens` /
    /// `max_tokens` / `display_name` per entry (the protocol ladder runs
    /// even against loopback — the local short-circuit belongs to the
    /// OpenAI-compatible protocol only; the credential enters through
    /// `--api-key-env`, env var set, real `discover()` lane, like every
    /// mock lane that presents a key). The wire half runs against the
    /// loopback mock — a NON-official host — so the ladder must present the
    /// caller's key as a standard BEARER there, with no
    /// `x-api-key`/`anthropic-version` (the old unconditional `x-api-key`
    /// made every non-official anthropic-protocol endpoint look
    /// unauthenticated). The OFFICIAL-host arm (`x-api-key` +
    /// `anthropic-version`, no bearer) cannot reach a loopback mock — the
    /// host gate keys on `api.anthropic.com` — so it is pinned by building
    /// the ladder's own factored request builder and reading its headers,
    /// the same without-a-network seam the connection lane's gateway-header
    /// test uses; that section also pins the gateway affinity header
    /// (`x-opencode-session`, derived from "models-probe") that is a no-op
    /// on the mock's loopback host.
    #[test]
    fn discover_anthropic_pagination_and_the_official_host_auth_split() {
        let page1 = r#"{"data":[{"id":"claude-a","display_name":"Claude A","max_input_tokens":200000,"max_tokens":8192}],"has_more":true}"#;
        let page2 = r#"{"data":[{"id":"claude-b","max_input_tokens":1000000}],"has_more":false}"#;
        let (base, log) =
            spawn_discover_mock(&[("/v1/models", vec![(200u16, page1), (200, page2)])]);
        let _env_lock = ENV_LOCK.lock().unwrap_or_else(|p| p.into_inner());
        let _key = TempEnv::set("PINVOU_TEST_DISCOVER_ANTHROPIC_KEY", "probe-key");
        let outcome = discover(
            &base,
            Some("PINVOU_TEST_DISCOVER_ANTHROPIC_KEY"),
            None,
            Some(DiscoveryProtocol::Anthropic),
            true,
            OutputMode::Human,
        )
        .expect("a completed discovery is a result, not a command failure");
        assert_eq!(outcome.exit_code, ExitCode::Success);
        let listing: serde_json::Value =
            serde_json::from_str(&outcome.stdout).expect("single-line json");
        assert_eq!(listing["status"], "listed");
        assert_eq!(listing["models"].as_array().expect("models array").len(), 2);
        assert_eq!(listing["models"][0]["context_window_tokens"], 200000);
        assert_eq!(listing["models"][0]["max_output_tokens"], 8192);
        assert_eq!(listing["models"][0]["title"], "Claude A");
        assert_eq!(listing["models"][1]["context_window_tokens"], 1000000);
        assert_eq!(listing["truncated"], false);
        assert_eq!(
            listing["server_kind"],
            serde_json::Value::Null,
            "no short-circuit on the native protocol"
        );
        assert_eq!(log.hits_for("/v1/models"), 2, "two pages, one path");
        // Non-official host: the key goes out as the standard bearer.
        let bearers = log.header_values("/v1/models", "authorization");
        assert!(
            bearers.len() == 2 && bearers.iter().all(|value| value == "Bearer probe-key"),
            "a non-official host takes the bearer credential: {bearers:?}"
        );
        assert!(
            log.header_values("/v1/models", "x-api-key").is_empty()
                && log
                    .header_values("/v1/models", "anthropic-version")
                    .is_empty(),
            "the native headers belong to the official host only"
        );
        assert!(
            log.header_values("/v1/models", "x-opencode-session")
                .is_empty(),
            "off-gateway the affinity header is a no-op"
        );
        let queries = log.queries_for("/v1/models");
        assert_eq!(queries.len(), 2);
        assert_eq!(queries[0], "limit=1000");
        assert_eq!(
            queries[1], "limit=1000&after_id=claude-a",
            "the second page resumes from the first page's last id"
        );

        // The official-host arm, pinned on the ladder's own request builder
        // (nothing is sent): x-api-key + anthropic-version, no bearer, and
        // ASCII case-insensitivity of the host gate.
        let client = discovery_client().expect("discovery client singleton");
        for official_base in ["https://api.anthropic.com", "https://Api.Anthropic.COM/v1"] {
            let request = discovery_anthropic_request(
                client,
                format!("{official_base}/v1/models"),
                Some(" probe-key "),
                official_base,
            )
            .build()
            .unwrap();
            assert_eq!(
                request
                    .headers()
                    .get("x-api-key")
                    .map(|value| value.to_str().expect("header ascii")),
                Some("probe-key"),
                "{official_base}: the key is trimmed into x-api-key"
            );
            assert_eq!(
                request
                    .headers()
                    .get("anthropic-version")
                    .map(|value| value.to_str().expect("header ascii")),
                Some("2023-06-01")
            );
            assert!(
                request.headers().get("authorization").is_none(),
                "{official_base}: the official host never sends a bearer"
            );
        }
        // Keyless sends no auth header in either arm.
        for keyless_base in ["https://api.anthropic.com", "http://127.0.0.1:8000"] {
            let request = discovery_anthropic_request(
                client,
                format!("{keyless_base}/v1/models"),
                None,
                keyless_base,
            )
            .build()
            .unwrap();
            assert!(request.headers().get("x-api-key").is_none());
            assert!(request.headers().get("authorization").is_none());
            assert!(request.headers().get("anthropic-version").is_none());
        }
        // The gateway affinity header rides this ladder too (the GUI
        // attaches it on all three), with the shared "models-probe"
        // derivation — present on a gateway base, keyed on the ORIGINAL
        // base_url, not the request URL.
        let gateway = "https://opencode.ai/zen/go/v1";
        let request = discovery_anthropic_request(
            client,
            format!("{gateway}/v1/models"),
            Some("probe-key"),
            gateway,
        )
        .build()
        .unwrap();
        assert_eq!(
            request
                .headers()
                .get("x-opencode-session")
                .map(|value| value.to_str().expect("header ascii").to_owned()),
            Some(pinvou3_lib::model_probe::opencode_session_id_for(
                "models-probe"
            )),
            "the affinity value matches the shared models-probe derivation"
        );
    }

    /// The COMPAT ladder's gateway affinity header, pinned on its own
    /// request builder (round-5 review m1: the anthropic and gemini
    /// builders were pinned, but the compat lane — the lane the round-3
    /// finding was originally about — had no presence assertion, so
    /// deleting its `with_discovery_affinity` call kept every suite green
    /// while a gateway discovery 400'd with `MissingSessionID`). Same
    /// shared derivation, no-op off the gateway.
    #[test]
    fn discover_compat_request_carries_the_gateway_affinity_header() {
        let client = discovery_client().expect("discovery client singleton");
        let gateway = "https://opencode.ai/zen/go/v1";
        let request = discovery_openai_request(
            client,
            &format!("{gateway}/models"),
            Some("probe-key"),
            gateway,
        )
        .build()
        .unwrap();
        assert_eq!(
            request
                .headers()
                .get("x-opencode-session")
                .map(|value| value.to_str().expect("header ascii").to_owned()),
            Some(pinvou3_lib::model_probe::opencode_session_id_for(
                "models-probe"
            )),
            "the affinity value matches the shared models-probe derivation"
        );
        let request = discovery_openai_request(
            client,
            "https://api.example.com/v1/models",
            Some("probe-key"),
            "https://api.example.com/v1",
        )
        .build()
        .unwrap();
        assert!(
            request.headers().get("x-opencode-session").is_none(),
            "the affinity header is a gateway-only no-op off the gateway"
        );
    }

    /// A still-has_more run after the three-page cap ends TRUNCATED — the
    /// remainder is disclosed, never silently lost.
    #[test]
    fn discover_anthropic_page_cap_truncates() {
        let page = r#"{"data":[{"id":"m"}],"has_more":true}"#;
        let (base, log) =
            spawn_discover_mock(&[("/v1/models", vec![(200u16, page), (200, page), (200, page)])]);
        let listing = run_endpoint_discovery(&base, None, DiscoveryProtocol::Anthropic);
        assert_eq!(listing.status, ListingStatus::Listed);
        assert_eq!(listing.models.len(), 3, "one entry per fetched page");
        assert!(listing.truncated);
        assert_eq!(log.hits_for("/v1/models"), 3, "the cap is three pages");
    }

    /// The native lanes' total-entry cap (the GUI's same-wave
    /// `NATIVE_LISTING_CAP`): three still-more pages of 700 entries each
    /// accumulate 2100 rows, and both ladders end at exactly 2000 with the
    /// `truncated` flag — entry 2001 is disclosed, never silently kept or
    /// lost. (Exactly 2000 entries would stay unflagged, the same
    /// exact-boundary rule the OpenAI-compatible lane pins.)
    #[test]
    fn discover_native_listing_cap_truncates_at_2000_entries() {
        let anthropic_page = {
            let entries: Vec<serde_json::Value> = (0..700)
                .map(|index| {
                    serde_json::json!({ "id": format!("a{index}"), "max_input_tokens": 4096 })
                })
                .collect();
            serde_json::json!({ "data": entries, "has_more": true }).to_string()
        };
        // The route table is &'static; dynamically built bodies leak their
        // bytes for the test's lifetime, the same pattern the ollama
        // show-cap test uses for its 52-entry roster.
        let anthropic_page: &'static str = Box::leak(anthropic_page.into_boxed_str());
        let (base, log) = spawn_discover_mock(&[(
            "/v1/models",
            vec![
                (200u16, anthropic_page),
                (200, anthropic_page),
                (200, anthropic_page),
            ],
        )]);
        let listing = run_endpoint_discovery(&base, None, DiscoveryProtocol::Anthropic);
        assert_eq!(listing.status, ListingStatus::Listed);
        assert_eq!(
            listing.models.len(),
            2000,
            "2100 accumulated entries end at the cap"
        );
        assert!(listing.truncated, "the cap cut 100 entries off");
        assert_eq!(log.hits_for("/v1/models"), 3, "all three pages fetched");
        assert_eq!(listing.models[699].id, "a699", "page one intact");
        assert_eq!(listing.models[1399].id, "a699", "page two intact");
        assert_eq!(
            listing.models[1999].id, "a599",
            "the 2001st entry is the first casualty"
        );

        // Gemini: the same bound on the nextPageToken ladder.
        let gemini_page = {
            let entries: Vec<serde_json::Value> = (0..700)
                .map(|index| {
                    serde_json::json!({
                        "name": format!("models/g{index}"),
                        "supportedGenerationMethods": ["generateContent"],
                    })
                })
                .collect();
            serde_json::json!({ "models": entries, "nextPageToken": "next" }).to_string()
        };
        let gemini_page: &'static str = Box::leak(gemini_page.into_boxed_str());
        let (base, log) = spawn_discover_mock(&[(
            "/v1beta/models",
            vec![
                (200u16, gemini_page),
                (200, gemini_page),
                (200, gemini_page),
            ],
        )]);
        let listing = run_endpoint_discovery(&base, None, DiscoveryProtocol::Gemini);
        assert_eq!(listing.status, ListingStatus::Listed);
        assert_eq!(listing.models.len(), 2000);
        assert!(listing.truncated);
        assert_eq!(log.hits_for("/v1beta/models"), 3);
    }

    /// A configured root already ending in `/v1` appends `/models`
    /// directly (the `anthropic_messages_url` normalization rule) — no
    /// doubled version segment.
    #[test]
    fn discover_anthropic_v1_shaped_base_appends_directly() {
        let (base, log) = spawn_discover_mock(&[(
            "/v1/models",
            vec![(200u16, r#"{"data":[],"has_more":false}"#)],
        )]);
        let base = format!("{base}/v1");
        let listing = run_endpoint_discovery(&base, None, DiscoveryProtocol::Anthropic);
        assert_eq!(listing.status, ListingStatus::Listed);
        assert_eq!(log.hits_for("/v1/models"), 1);
        assert_eq!(log.hits_for("/v1/v1/models"), 0, "no doubled /v1");
    }

    /// Gemini: `/openai` (and `/v1beta`) suffixes stripped to the native
    /// root, `x-goog-api-key` auth, generateContent-only filtering and the
    /// `nextPageToken` pagination. The credential enters through
    /// `--api-key-env` (env var set, real `discover()` lane), like every
    /// mock lane that presents a key.
    #[test]
    fn discover_gemini_strips_suffixes_filters_and_paginates() {
        let page1 = r#"{"models":[
            {"name":"models/gemini-x","supportedGenerationMethods":["generateContent"],"inputTokenLimit":1000000,"outputTokenLimit":8192,"displayName":"Gemini X"},
            {"name":"models/embed-thing","supportedGenerationMethods":["embedContent"]}
        ],"nextPageToken":"tok-1"}"#;
        let page2 = r#"{"models":[{"name":"models/gemini-y","supportedGenerationMethods":["generateContent"]}]}"#;
        let (base, log) =
            spawn_discover_mock(&[("/v1beta/models", vec![(200u16, page1), (200, page2)])]);
        let base = format!("{base}/openai");
        let _env_lock = ENV_LOCK.lock().unwrap_or_else(|p| p.into_inner());
        let _key = TempEnv::set("PINVOU_TEST_DISCOVER_GEMINI_KEY", "goog-key");
        let outcome = discover(
            &base,
            Some("PINVOU_TEST_DISCOVER_GEMINI_KEY"),
            None,
            Some(DiscoveryProtocol::Gemini),
            true,
            OutputMode::Human,
        )
        .expect("a completed discovery is a result, not a command failure");
        assert_eq!(outcome.exit_code, ExitCode::Success);
        let listing: serde_json::Value =
            serde_json::from_str(&outcome.stdout).expect("single-line json");
        assert_eq!(listing["status"], "listed");
        let ids: Vec<&str> = listing["models"]
            .as_array()
            .expect("models array")
            .iter()
            .map(|model| model["id"].as_str().expect("every row carries an id"))
            .collect();
        assert_eq!(
            ids,
            ["gemini-x", "gemini-y"],
            "the embed entry is filtered out"
        );
        assert_eq!(listing["models"][0]["context_window_tokens"], 1000000);
        assert_eq!(listing["models"][0]["title"], "Gemini X");
        assert_eq!(listing["truncated"], false);
        assert_eq!(log.hits_for("/v1beta/models"), 2);
        let keys = log.header_values("/v1beta/models", "x-goog-api-key");
        assert!(
            keys.len() == 2 && keys.iter().all(|value| value == "goog-key"),
            "every page presents x-goog-api-key: {keys:?}"
        );
        assert!(
            log.header_values("/v1beta/models", "x-opencode-session")
                .is_empty(),
            "off-gateway the affinity header is a no-op"
        );
        let queries = log.queries_for("/v1beta/models");
        assert_eq!(queries[0], "pageSize=1000");
        assert_eq!(queries[1], "pageSize=1000&pageToken=tok-1");
        // The gateway session-affinity header rides this ladder too (the
        // GUI attaches it on all three; round-3 review minor made the CLI
        // match). A loopback mock can never be a gateway, so the presence
        // half is pinned on the ladder's own factored request builder —
        // the same without-a-network seam the connection lane's gateway
        // header test uses — including the shared "models-probe" derivation
        // and the host-agnostic `x-goog-api-key` (no anthropic-style host
        // split on the gemini ladder).
        let client = discovery_client().expect("discovery client singleton");
        let gateway = "https://opencode.ai/zen/go/v1";
        let request = discovery_gemini_request(
            client,
            format!("{gateway}/v1beta/models"),
            Some("goog-key"),
            gateway,
        )
        .build()
        .unwrap();
        assert_eq!(
            request
                .headers()
                .get("x-opencode-session")
                .map(|value| value.to_str().expect("header ascii").to_owned()),
            Some(pinvou3_lib::model_probe::opencode_session_id_for(
                "models-probe"
            )),
            "the affinity value matches the shared models-probe derivation"
        );
        assert_eq!(
            request
                .headers()
                .get("x-goog-api-key")
                .map(|value| value.to_str().expect("header ascii").to_owned()),
            Some("goog-key".to_owned()),
            "the gemini ladder authenticates with x-goog-api-key on every host"
        );
    }

    /// The ollama chain end to end: `/api/tags` for the downloaded list,
    /// `/api/ps` for the loaded set + effective context, `/api/show` only
    /// for the entry the ps table could not answer — and the GGUF training
    /// window never adopted.
    #[test]
    fn discover_ollama_walks_ps_tags_show_chain() {
        let tags = r#"{"models":[{"name":"llama3:latest"},{"name":"qwen2:7b"}]}"#;
        let ps = r#"{"models":[{"name":"llama3:latest","context_length":8192}]}"#;
        // No num_ctx declaration: only the GGUF training cap is present, and
        // that is deliberately not adopted.
        let show =
            r#"{"parameters":"temperature 0.7","model_info":{"qwen2.context_length":32768}}"#;
        let (base, log) = spawn_discover_mock(&discover_routes(&[
            ("/api/tags", vec![(200u16, tags), (200, tags)]),
            ("/api/ps", vec![(200u16, ps)]),
            ("/api/show", vec![(200u16, show)]),
        ]));
        let listing = run_endpoint_discovery(&base, None, DiscoveryProtocol::OpenAiCompatible);
        assert_eq!(listing.status, ListingStatus::Listed);
        assert_eq!(listing.server_kind, Some("ollama"));
        assert!(!listing.truncated);
        assert_eq!(listing.models.len(), 2);
        assert_eq!(listing.models[0].id, "llama3:latest");
        assert_eq!(
            listing.models[0].context_window_tokens,
            Some(8192),
            "the /api/ps effective value"
        );
        assert_eq!(listing.models[0].loaded, Some(true));
        assert_eq!(
            listing.models[1].context_window_tokens, None,
            "the /api/show GGUF training cap must NOT fill the window"
        );
        assert_eq!(listing.models[1].loaded, Some(false));
        assert_eq!(
            log.hits_for("/api/tags"),
            2,
            "the candidate probe plus the listing fetch"
        );
        assert_eq!(log.hits_for("/api/ps"), 1);
        assert_eq!(
            log.hits_for("/api/show"),
            1,
            "only the entry without a ps fact is queried"
        );
    }

    /// The show-lookup budget: at most the first 50 context-MISSING entries
    /// get a `/api/show` round trip; more missing entries than the cap flag
    /// `truncated` (every model still listed).
    #[test]
    fn discover_ollama_show_lookups_cap_at_fifty() {
        // 52 tags, the ps table answers one: 51 missing > 50 → truncated,
        // 50 show queries issued.
        let tags_json = serde_json::json!({
            "models": (0..52).map(|index| serde_json::json!({ "name": format!("m{index:02}") })).collect::<Vec<_>>()
        })
        .to_string();
        // The route table is &'static; the one dynamically built body here
        // leaks its bytes for the test's lifetime (a 52-entry roster).
        let tags: &'static str = Box::leak(tags_json.into_boxed_str());
        let ps = r#"{"models":[{"name":"m00","context_length":4096}]}"#;
        let show = r#"{"parameters":"num_ctx 2048"}"#;
        let (base, log) = spawn_discover_mock(&discover_routes(&[
            ("/api/tags", vec![(200u16, tags), (200, tags)]),
            ("/api/ps", vec![(200u16, ps)]),
            ("/api/show", vec![(200u16, show); 50]),
        ]));
        let listing = run_endpoint_discovery(&base, None, DiscoveryProtocol::OpenAiCompatible);
        assert_eq!(listing.status, ListingStatus::Listed);
        assert_eq!(listing.models.len(), 52, "every downloaded model is listed");
        assert!(
            listing.truncated,
            "51 missing facts over the 50 cap flag truncation"
        );
        assert_eq!(log.hits_for("/api/show"), 50, "the budget is 50 lookups");
        assert_eq!(
            listing.models[1].context_window_tokens,
            Some(2048),
            "the looked-up num_ctx lands endpoint-sourced"
        );
        assert_eq!(
            listing.models[51].context_window_tokens, None,
            "entries past the budget stay undeclared"
        );
    }

    /// Round-3 review M4b: a bare local base (no `/v1` segment) whose
    /// `{base}/models` 404s retries `{base}/v1/models` once — the GUI's
    /// `ladder_openai_local` mirror. The GUI listed here; the CLI previously
    /// pinned the same healthy vLLM as `unsupported(404)`, contradicting the
    /// mirror claim. The kind probe (vLLM owned_by via `/v1/models`) and the
    /// listing retry are the two `/v1/models` hits.
    #[test]
    fn discover_bare_local_base_retries_v1_models() {
        // Queue shape (the candidate round runs first): the kind probe's
        // primary `/v1/models` 404s and its `/models` fallback 404s; the
        // ladder's primary `/models` 404s again; the bare-base listing
        // retry finally hits `/v1/models` and lists.
        let (base, log) = spawn_discover_mock(&discover_routes(&[
            ("/models", vec![(404u16, "{}"), (404, "{}")]),
            (
                "/v1/models",
                vec![
                    (404u16, "{}"),
                    (
                        200u16,
                        r#"{"data":[{"id":"bare-vllm","max_model_len":4096}]}"#,
                    ),
                ],
            ),
        ]));
        let listing = run_endpoint_discovery(&base, None, DiscoveryProtocol::OpenAiCompatible);
        assert_eq!(listing.status, ListingStatus::Listed);
        assert_eq!(listing.server_kind, Some("generic"));
        assert_eq!(listing.models.len(), 1);
        assert_eq!(listing.models[0].id, "bare-vllm");
        assert_eq!(listing.models[0].context_window_tokens, Some(4096));
        assert_eq!(
            log.hits_for("/models"),
            2,
            "the kind probe fallback plus the ladder primary"
        );
        assert_eq!(
            log.hits_for("/v1/models"),
            2,
            "the kind probe primary plus the bare-base listing retry"
        );
    }

    /// Round-3 review M4a: a detected Ollama whose `/api/tags` fails
    /// TRANSIENTLY (busy 503) reports the REAL classification (error, 503)
    /// after the re-check — never `unsupported(404)` from a compat-ladder
    /// rerun. The GUI's `ollama_native_failure` invariant, mirrored: hit 1
    /// is the kind probe, hit 2 the ladder fetch, hit 3 the re-check; the
    /// same 503 twice is a confirmed transient, not a shape verdict.
    #[test]
    fn discover_busy_ollama_reports_real_failure_not_unsupported() {
        let tags = r#"{"models":[{"name":"llama3:latest"}]}"#;
        let (base, log) = spawn_discover_mock(&discover_routes(&[
            ("/api/tags", vec![(200u16, tags), (503, "{}"), (503, "{}")]),
            ("/api/ps", vec![(503u16, "{}")]),
        ]));
        let listing = run_endpoint_discovery(&base, None, DiscoveryProtocol::OpenAiCompatible);
        assert_eq!(
            listing.status,
            ListingStatus::Error,
            "a busy Ollama is a retryable error, not \"endpoint has no list interface\""
        );
        assert_eq!(listing.http_status, Some(503));
        assert_eq!(listing.server_kind, Some("ollama"));
        assert_eq!(
            log.hits_for("/api/tags"),
            3,
            "kind probe + ladder fetch + the transient re-check"
        );
    }

    /// The re-check's recovery arm: the re-run `/api/tags` answers
    /// well-formed (here: an empty roster), so the historical fall-back
    /// semantics stand — the compat ladder decides (unsupported on this
    /// mock, via the local `/v1` retry).
    #[test]
    fn discover_ollama_transient_recheck_ok_falls_back_to_compat() {
        let tags = r#"{"models":[{"name":"llama3:latest"}]}"#;
        let (base, log) = spawn_discover_mock(&discover_routes(&[
            (
                "/api/tags",
                vec![(200u16, tags), (503, "{}"), (200u16, r#"{"models":[]}"#)],
            ),
            ("/api/ps", vec![(503u16, "{}")]),
            ("/models", vec![(404u16, "{}")]),
            ("/v1/models", vec![(404u16, "{}"), (404u16, "{}")]),
        ]));
        let listing = run_endpoint_discovery(&base, None, DiscoveryProtocol::OpenAiCompatible);
        assert_eq!(listing.status, ListingStatus::Unsupported);
        assert_eq!(listing.server_kind, Some("ollama"));
        assert_eq!(log.hits_for("/api/tags"), 3);
    }

    /// The recheck's recovery arm (round-5 GUI parity for the round-3 m1-6
    /// retry): a recheck that comes back healthy AND NON-EMPTY retries the
    /// native listing once — the blip passed, so the CLI must report the
    /// native facts (`/api/ps` loaded state + effective windows) instead of
    /// collapsing to the compat ladder, which on an `/api`-only deployment
    /// would report `unsupported(404)` where the GUI lists. Mirrors the
    /// GUI's `ollama_transient_blip_retries_native_after_healthy_recheck`
    /// fixture: tags hit 4× (kind + ladder 503 + recheck + retry), ps 2×
    /// (ladder + retry), show 0× (ps already carried the effective window),
    /// and the compat ladder is never entered. The retry cannot loop: it
    /// runs without a second recheck.
    #[test]
    fn discover_ollama_transient_recheck_retries_native_when_healthy() {
        let tags = r#"{"models":[{"name":"llama3:latest"}]}"#;
        let ps = r#"{"models":[{"name":"llama3:latest","context_length":8192}]}"#;
        let (base, log) = spawn_discover_mock(&discover_routes(&[
            (
                "/api/tags",
                vec![(200u16, tags), (503, "{}"), (200u16, tags), (200u16, tags)],
            ),
            ("/api/ps", vec![(200u16, ps), (200u16, ps)]),
        ]));
        let listing = run_endpoint_discovery(&base, None, DiscoveryProtocol::OpenAiCompatible);
        assert_eq!(
            listing.status,
            ListingStatus::Listed,
            "a healthy non-empty recheck retries the native listing instead of the compat ladder"
        );
        assert_eq!(listing.server_kind, Some("ollama"));
        assert!(!listing.truncated);
        assert_eq!(listing.models.len(), 1);
        assert_eq!(listing.models[0].id, "llama3:latest");
        assert_eq!(
            listing.models[0].context_window_tokens,
            Some(8_192),
            "the retried listing carries the /api/ps effective window"
        );
        assert_eq!(
            log.hits_for("/api/tags"),
            4,
            "kind probe + ladder fetch + recheck + the single native retry"
        );
        assert_eq!(log.hits_for("/api/ps"), 2, "ladder + retry");
        assert_eq!(
            log.hits_for("/api/show"),
            0,
            "ps already carried the window"
        );
    }

    /// Round-3 review minor: a malformed `has_more` ("yes" as a string)
    /// ends the run TRUNCATED after one page — never silently complete, and
    /// no blind extra page. (The old `unwrap_or(false)` collapsed it to an
    /// untruncated complete listing.)
    #[test]
    fn discover_anthropic_malformed_has_more_ends_truncated() {
        let (base, log) = spawn_discover_mock(&discover_routes(&[(
            "/v1/models",
            vec![(
                200u16,
                r#"{"data":[{"id":"claude-a","max_input_tokens":200000}],"has_more":"yes"}"#,
            )],
        )]));
        let listing = run_endpoint_discovery(&base, None, DiscoveryProtocol::Anthropic);
        assert_eq!(listing.status, ListingStatus::Listed);
        assert!(
            listing.truncated,
            "malformed has_more must not read complete"
        );
        assert_eq!(listing.models.len(), 1);
        assert_eq!(log.hits_for("/v1/models"), 1, "no blind extra page");
    }

    /// Round-3 review minor: an entry WITHOUT `supportedGenerationMethods`
    /// is kept (a gateway omitting the field must not filter the listing to
    /// zero rows); only an explicit list without generateContent filters.
    #[test]
    fn discover_gemini_entry_without_generation_methods_is_kept() {
        let (base, log) = spawn_discover_mock(&discover_routes(&[(
            "/v1beta/models",
            vec![(
                200u16,
                r#"{"models":[
                    {"name":"models/gateway-pro","inputTokenLimit":960000},
                    {"name":"models/gateway-embed",
                     "supportedGenerationMethods":["embeddingContent"]}
                ]}"#,
            )],
        )]));
        let listing = run_endpoint_discovery(&base, None, DiscoveryProtocol::Gemini);
        assert_eq!(listing.status, ListingStatus::Listed);
        assert_eq!(
            listing.models.len(),
            1,
            "missing-field kept, embedding filtered"
        );
        assert_eq!(listing.models[0].id, "gateway-pro");
        assert_eq!(listing.models[0].context_window_tokens, Some(960_000));
        assert_eq!(log.hits_for("/v1beta/models"), 1);
    }

    /// The lmstudio ladder's non-listing-v0 recovery (round-4 review M5,
    /// subsuming the round-3 keyed-fallback minor): a v0 round that stops
    /// yielding a usable listing between the candidate round and the ladder
    /// fetch (here: empty `data`) falls to the KEYED local
    /// OpenAI-compatible ladder — `{base}/models` first, the
    /// `/v1/models` retry on 404/405 — the GUI's `ladder_openai_local`
    /// mirror, not a narrower direct `/v1/models` hop. Every leg of the
    /// compat ladder rides the caller's key.
    #[test]
    fn discover_lmstudio_v0_failure_rides_the_keyed_compat_ladder() {
        let (base, log) = spawn_discover_mock(&discover_routes(&[
            (
                "/api/v0/models",
                vec![
                    (
                        200u16,
                        r#"{"data":[{"id":"warmup","state":"loaded","loaded_context_length":8}]}"#,
                    ),
                    (200u16, r#"{"data":[]}"#),
                ],
            ),
            (
                "/v1/models",
                vec![
                    (
                        200u16,
                        r#"{"data":[{"id":"authed-x","max_model_len":4096}]}"#,
                    ),
                    (200, r#"{"data":[{"id":"authed-x","max_model_len":4096}]}"#),
                ],
            ),
        ]));
        let listing = run_endpoint_discovery(
            &base,
            Some("sk-live-123"),
            DiscoveryProtocol::OpenAiCompatible,
        );
        assert_eq!(listing.status, ListingStatus::Listed);
        assert_eq!(listing.server_kind, Some("lm_studio"));
        assert_eq!(listing.models[0].id, "authed-x");
        // Both `/v1/models` rounds (the kind probe and the compat retry)
        // ride the caller's key, and so does the `{base}/models` first leg
        // the compat ladder tries before its 404-driven retry.
        assert_eq!(
            log.header_values("/v1/models", "authorization"),
            vec![
                "Bearer sk-live-123".to_string(),
                "Bearer sk-live-123".to_string()
            ],
            "the compat fallback must send the caller's key"
        );
        assert_eq!(
            log.header_values("/models", "authorization"),
            vec!["Bearer sk-live-123".to_string()],
            "the compat ladder's first leg is keyed too"
        );
        assert_eq!(log.hits_for("/api/v0/models"), 2);
        assert_eq!(log.hits_for("/models"), 1, "the compat ladder's first leg");
        assert_eq!(log.hits_for("/v1/models"), 2);
    }

    /// Round-4 review M5: an authenticated LM Studio answers the keyless
    /// native v0 round with 401 — a DECIDED status the old ladder reported
    /// terminally as `auth_required`, where the GUI (whose
    /// `lmstudio_discovered` returns `None` on ANY v0 failure) falls through
    /// to the keyed compat ladder and LISTS. The queue order is
    /// deterministic because the candidate round completes before the
    /// ladder starts: the candidate sees the usable v0 shape (kind =
    /// lmstudio), the ladder's own v0 fetch eats the 401.
    #[test]
    fn discover_lmstudio_v0_auth_failure_lists_through_the_keyed_ladder() {
        let (base, log) = spawn_discover_mock(&discover_routes(&[
            (
                "/api/v0/models",
                vec![
                    (
                        200u16,
                        r#"{"data":[{"id":"warmup","state":"loaded","loaded_context_length":8}]}"#,
                    ),
                    (401u16, r#"{"error":"unauthorized"}"#),
                ],
            ),
            (
                "/v1/models",
                vec![
                    (
                        200u16,
                        r#"{"data":[{"id":"authed-x","max_model_len":4096}]}"#,
                    ),
                    (200, r#"{"data":[{"id":"authed-x","max_model_len":4096}]}"#),
                ],
            ),
        ]));
        let listing = run_endpoint_discovery(
            &base,
            Some("sk-live-123"),
            DiscoveryProtocol::OpenAiCompatible,
        );
        assert_eq!(
            listing.status,
            ListingStatus::Listed,
            "a v0 401 must not terminate the ladder where the GUI lists"
        );
        assert_eq!(listing.server_kind, Some("lm_studio"));
        assert_eq!(listing.models[0].id, "authed-x");
        assert_eq!(listing.models[0].context_window_tokens, Some(4096));
        assert_eq!(log.hits_for("/api/v0/models"), 2, "candidate plus ladder");
        assert_eq!(log.hits_for("/models"), 1, "the compat ladder's first leg");
        assert_eq!(
            log.hits_for("/v1/models"),
            2,
            "the kind probe plus the compat retry"
        );
        assert_eq!(
            log.header_values("/v1/models", "authorization"),
            vec![
                "Bearer sk-live-123".to_string(),
                "Bearer sk-live-123".to_string()
            ],
            "the keyed retry carries the credential the v0 round lacked"
        );
    }

    /// The v0 round failing at the TRANSPORT layer (the mock serves exactly
    /// one usable v0 answer — the candidate's — and closes every later
    /// connection without an HTTP response): the ladder re-enters the keyed
    /// compat ladder, whose own transport failure surfaces at its REAL
    /// class — `error` with transport `network` and no http status — never
    /// laundered into `unsupported` by the 404 default of a live-but-broken
    /// endpoint.
    #[test]
    fn discover_lmstudio_v0_transport_failure_surfaces_the_real_class() {
        let (base, log) = spawn_discover_v0_then_close_mock();
        let listing = run_endpoint_discovery(
            &base,
            Some("sk-live-123"),
            DiscoveryProtocol::OpenAiCompatible,
        );
        assert_eq!(listing.status, ListingStatus::Error);
        assert_eq!(listing.http_status, None);
        assert_eq!(
            listing.transport,
            Some("network"),
            "a connection closed before any response is a transport break"
        );
        assert_eq!(
            listing.server_kind,
            Some("lm_studio"),
            "the candidate's v0 answer selected the lmstudio branch"
        );
        assert!(listing.models.is_empty(), "failures carry no half data");
        assert_eq!(log.hits_for("/api/v0/models"), 2, "candidate plus ladder");
        assert_eq!(
            log.hits_for("/models"),
            1,
            "the compat ladder's first leg fails at transport and does not retry"
        );
        assert_eq!(
            log.hits_for("/v1/models"),
            1,
            "only the candidate kind probe; a transport failure never retries"
        );
    }

    /// The transport-failure mock for
    /// [`discover_lmstudio_v0_transport_failure_surfaces_the_real_class`]:
    /// the FIRST `/api/v0/models` request (the candidate round's signature
    /// probe) is answered with a usable v0 listing — that is what selects
    /// the `lmstudio` kind — and every LATER request on any path is served
    /// by accepting the connection and closing it WITHOUT an HTTP response,
    /// the transport break a crashed or killed server produces (distinct
    /// from [`spawn_discover_truncated_mock`]'s mid-BODY cut: here no
    /// status line is ever sent, so the request fails at the transport
    /// layer). Same log type as [`spawn_discover_mock`].
    fn spawn_discover_v0_then_close_mock() -> (String, std::sync::Arc<DiscoverMockLog>) {
        use std::io::Read as _;
        use std::sync::Arc;
        use std::sync::atomic::{AtomicBool, Ordering};

        let listener =
            std::net::TcpListener::bind("127.0.0.1:0").expect("bind v0-then-close mock listener");
        let addr = listener
            .local_addr()
            .expect("v0-then-close mock listener addr");
        let served_v0 = AtomicBool::new(false);
        let log = Arc::new(DiscoverMockLog::default());
        let log_thread = log.clone();
        std::thread::spawn(move || {
            for stream in listener.incoming().take(50) {
                let Ok(mut stream) = stream else { continue };
                let mut buf = Vec::new();
                let mut chunk = [0u8; 8192];
                loop {
                    match stream.read(&mut chunk) {
                        Ok(0) | Err(_) => break,
                        Ok(n) => buf.extend_from_slice(&chunk[..n]),
                    }
                    if buf.windows(4).any(|window| window == b"\r\n\r\n") {
                        break;
                    }
                }
                let request = String::from_utf8_lossy(&buf).into_owned();
                let target = request
                    .split("\r\n")
                    .next()
                    .unwrap_or("")
                    .split_whitespace()
                    .nth(1)
                    .unwrap_or("")
                    .to_owned();
                let path = target.split('?').next().unwrap_or("").to_owned();
                {
                    let mut hits = log_thread.hits.lock().unwrap_or_else(|p| p.into_inner());
                    *hits.entry(path.clone()).or_insert(0) += 1;
                }
                let first_v0 = path == "/api/v0/models" && !served_v0.swap(true, Ordering::SeqCst);
                if first_v0 {
                    let body =
                        r#"{"data":[{"id":"warmup","state":"loaded","loaded_context_length":8}]}"#;
                    let response = format!(
                        "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                        body.len()
                    );
                    let _ = std::io::Write::write_all(&mut stream, response.as_bytes());
                }
                // Otherwise drop the stream with nothing written: the client
                // sees a connection closed before any response byte — the
                // transport failure under test.
            }
        });
        (format!("http://{addr}"), log)
    }

    /// Round-3 test-gap pin: the CLI has NO catalog, so `SOURCE` is always
    /// `endpoint` and a catalog-known id with no self-reported lengths stays
    /// UNDECLARED. The GUI's local-lane catalog skip (round-3 review M1)
    /// must never grow a CLI twin by accident.
    #[test]
    fn discover_never_fills_lengths_from_a_catalog() {
        let (base, _log) = spawn_discover_mock(&discover_routes(&[(
            "/models",
            vec![
                (
                    200u16,
                    r#"{"data":[{"id":"kimi-k3"},{"id":"deepseek-r1-distill-qwen-7b"}]}"#,
                ),
                (
                    200,
                    r#"{"data":[{"id":"kimi-k3"},{"id":"deepseek-r1-distill-qwen-7b"}]}"#,
                ),
            ],
        )]));
        let listing = run_endpoint_discovery(&base, None, DiscoveryProtocol::OpenAiCompatible);
        assert_eq!(listing.status, ListingStatus::Listed);
        for model in &listing.models {
            assert_eq!(
                model.context_window_tokens, None,
                "{}: the CLI lane has no catalog back-fill",
                model.id
            );
            assert_eq!(model.context_from, None);
            assert_eq!(model.max_output_tokens, None);
        }
    }

    /// LM Studio: the v0 listing is served twice (candidate + ladder) and
    /// carries loaded states; a v0 answer that stops yielding a usable
    /// listing between the candidate round and the ladder fetch (the race
    /// the fallback exists for) falls back to `/v1/models` in the
    /// OpenAI-compatible shape.
    #[test]
    fn discover_lmstudio_uses_v0_and_falls_back_to_v1() {
        let v0 = r#"{"data":[
            {"id":"loaded","state":"loaded","loaded_context_length":12918,"max_context_length":131072},
            {"id":"cold","state":"not-loaded","max_context_length":4096}
        ]}"#;
        let (base, log) = spawn_discover_mock(&discover_routes(&[(
            "/api/v0/models",
            vec![(200u16, v0), (200, v0)],
        )]));
        let listing = run_endpoint_discovery(&base, None, DiscoveryProtocol::OpenAiCompatible);
        assert_eq!(listing.status, ListingStatus::Listed);
        assert_eq!(
            listing.server_kind,
            Some("lm_studio"),
            "discover reports the GUI vocabulary, not the detector's internal spelling"
        );
        assert_eq!(listing.models.len(), 2);
        assert_eq!(
            listing.models[0].context_window_tokens,
            Some(12918),
            "the served window; the capability cap stays refused"
        );
        assert_eq!(listing.models[1].loaded, Some(false));
        assert_eq!(log.hits_for("/api/v0/models"), 2);
        // The candidate signature probe fetched /v1/models once (all-miss
        // 404); the ladder never fell back.
        assert_eq!(log.hits_for("/v1/models"), 1);

        // The candidate round sees a usable v0 listing (kind = lmstudio),
        // but the ladder's own v0 fetch comes back EMPTY: the fallback
        // serves the listing from `/v1/models` (loaded unknown). The queue
        // order is deterministic because the candidate round completes
        // before the ladder starts.
        let (base, log) = spawn_discover_mock(&discover_routes(&[
            (
                "/api/v0/models",
                vec![
                    (
                        200u16,
                        r#"{"data":[{"id":"warmup","state":"loaded","loaded_context_length":8}]}"#,
                    ),
                    (200, r#"{"data":[]}"#),
                ],
            ),
            (
                "/v1/models",
                vec![(200u16, r#"{"data":[{"id":"x","max_model_len":4096}]}"#); 2],
            ),
        ]));
        let listing = run_endpoint_discovery(&base, None, DiscoveryProtocol::OpenAiCompatible);
        assert_eq!(listing.status, ListingStatus::Listed);
        assert_eq!(listing.server_kind, Some("lm_studio"));
        assert_eq!(listing.models.len(), 1);
        assert_eq!(listing.models[0].id, "x");
        assert_eq!(listing.models[0].context_window_tokens, Some(4096));
        assert_eq!(
            listing.models[0].loaded, None,
            "the fallback shape has no state fact"
        );
        assert_eq!(
            log.hits_for("/api/v0/models"),
            2,
            "candidate round plus the ladder fetch"
        );
        assert_eq!(
            log.hits_for("/v1/models"),
            2,
            "the candidate probe plus the ladder's fallback"
        );
    }

    /// The redaction doctrine: transport failures classify from reqwest's
    /// structured flags, so the error row carries NEITHER the raw error text
    /// (URL and userinfo included) NOR the api key. The key now enters
    /// through `--api-key-env`, so the whole lane runs end to end: env var
    /// set, real `discover()` call, both output modes. Port 1 is refused
    /// locally, so the test stays hermetic.
    #[test]
    fn discover_transport_failure_leaks_neither_url_nor_key() {
        let _env_lock = ENV_LOCK.lock().unwrap_or_else(|p| p.into_inner());
        let _key = TempEnv::set("PINVOU_TEST_DISCOVER_LEAK_KEY", "super-secret-key");
        for (json, output) in [(false, OutputMode::Human), (true, OutputMode::Json)] {
            let outcome = discover(
                "http://user:pass@127.0.0.1:1",
                Some("PINVOU_TEST_DISCOVER_LEAK_KEY"),
                None,
                Some(DiscoveryProtocol::OpenAiCompatible),
                json,
                output,
            )
            .expect("a completed discovery is a result, not a command failure");
            assert_eq!(outcome.exit_code, ExitCode::Failed);
            if json {
                let value: serde_json::Value =
                    serde_json::from_str(&outcome.stdout).expect("single-line json");
                assert_eq!(value["status"], "error");
                assert_eq!(value["transport"], "connect");
                assert_eq!(value["http_status"], serde_json::Value::Null);
            }
            for secret in ["user:pass", "127.0.0.1:1", "super-secret-key"] {
                assert!(
                    !outcome.stdout.contains(secret),
                    "{output:?} output must not contain credentials or connection details"
                );
            }
        }
    }

    /// The env→value step inherits probe-local's contract: a named-but-unset
    /// or set-but-empty variable fails the command as a host failure
    /// (exit 1, after the usage gates), the message names the VARIABLE and
    /// never echoes any value.
    #[test]
    fn discover_key_env_var_failures_name_the_variable_not_the_value() {
        let _env_lock = ENV_LOCK.lock().unwrap_or_else(|p| p.into_inner());
        assert!(
            std::env::var("PINVOU_TEST_DISCOVER_UNSET_KEY").is_err(),
            "precondition: this test's missing-variable name must start unset"
        );
        let missing = discover(
            "http://127.0.0.1:1",
            Some("PINVOU_TEST_DISCOVER_UNSET_KEY"),
            None,
            Some(DiscoveryProtocol::Anthropic),
            true,
            OutputMode::Human,
        )
        .expect_err("a named-but-unset key variable fails the command");
        assert_eq!(missing.exit_code(), ExitCode::Failed);
        let message = missing.to_string();
        assert!(
            message.contains("PINVOU_TEST_DISCOVER_UNSET_KEY") && message.contains("is not set"),
            "the error names the variable: {message}"
        );
        let _empty = TempEnv::set("PINVOU_TEST_DISCOVER_EMPTY_KEY", "   ");
        let empty = discover(
            "http://127.0.0.1:1",
            Some("PINVOU_TEST_DISCOVER_EMPTY_KEY"),
            None,
            Some(DiscoveryProtocol::Anthropic),
            true,
            OutputMode::Human,
        )
        .expect_err("a set-but-empty key variable fails the command");
        assert_eq!(empty.exit_code(), ExitCode::Failed);
        let message = empty.to_string();
        assert!(
            message.contains("PINVOU_TEST_DISCOVER_EMPTY_KEY")
                && message.contains("is set but empty"),
            "the error names the variable: {message}"
        );
    }

    /// The trim half of `resolve_discover_api_key`'s contract (the one
    /// `support::resolve_secret` documents): environment secrets routinely
    /// carry a trailing newline (`read KEY < key.txt`, a CI secret store, a
    /// `.env` loader), and the resolver must return the credential, not the
    /// raw variable — a "\n" pasted into the Authorization header is a
    /// silent 401 generator. A variable that is blank after trimming still
    /// hits the set-but-empty refusal, never an anonymous round.
    #[test]
    fn discover_env_key_is_trimmed_and_blank_after_trim_is_refused() {
        let _env_lock = ENV_LOCK.lock().unwrap_or_else(|p| p.into_inner());
        let _key = TempEnv::set("PINVOU_TEST_DISCOVER_TRIM_KEY", "sk-x\n");
        assert_eq!(
            resolve_discover_api_key("PINVOU_TEST_DISCOVER_TRIM_KEY").expect("a usable value"),
            "sk-x",
            "the resolver returns the credential without the trailing newline"
        );

        // End to end: the value that reaches the wire carries no newline.
        let body = r#"{"data":[{"id":"m"}]}"#;
        let (base, log) = spawn_discover_mock(&discover_routes(&[(
            "/models",
            vec![(200u16, body), (200, body)],
        )]));
        let outcome = discover(
            &base,
            Some("PINVOU_TEST_DISCOVER_TRIM_KEY"),
            None,
            Some(DiscoveryProtocol::OpenAiCompatible),
            true,
            OutputMode::Json,
        )
        .expect("a completed discovery is a result, not a command failure");
        assert_eq!(outcome.exit_code, ExitCode::Success);
        let bearers = log.header_values("/models", "authorization");
        assert!(
            bearers.len() == 2 && bearers.iter().all(|value| value == "Bearer sk-x"),
            "every request presents the trimmed credential: {bearers:?}"
        );

        // Blank after trim: the set-but-empty refusal, not a keyless round.
        let _blank = TempEnv::set("PINVOU_TEST_DISCOVER_TRIM_KEY", " \n\t");
        let error = discover(
            "http://127.0.0.1:1",
            Some("PINVOU_TEST_DISCOVER_TRIM_KEY"),
            None,
            Some(DiscoveryProtocol::OpenAiCompatible),
            true,
            OutputMode::Human,
        )
        .expect_err("a blank-after-trim variable fails the command");
        assert_eq!(error.exit_code(), ExitCode::Failed);
        let message = error.to_string();
        assert!(
            message.contains("PINVOU_TEST_DISCOVER_TRIM_KEY")
                && message.contains("is set but empty"),
            "the refusal names the variable, never the value: {message}"
        );
    }

    /// The rendering contract: the table for a listed run (exit 0), the
    /// status row + hint for failures (exit 1), and the `--json` payload
    /// byte-identical in field names, snake_case vocabulary and null shape
    /// to the GUI's `EndpointModelsListing` serialization.
    #[test]
    fn discover_rendering_and_exit_codes_are_pinned() {
        let listed = EndpointModelsListing {
            status: ListingStatus::Listed,
            http_status: None,
            transport: None,
            server_kind: Some("ollama"),
            models: vec![
                DiscoveredModel {
                    id: "big-model".to_owned(),
                    context_window_tokens: Some(131072),
                    context_from: Some(ModelFactSource::Endpoint),
                    max_output_tokens: Some(8192),
                    output_from: Some(ModelFactSource::Endpoint),
                    loaded: Some(true),
                    title: None,
                },
                DiscoveredModel {
                    id: "cold|model".to_owned(),
                    context_window_tokens: None,
                    context_from: None,
                    max_output_tokens: None,
                    output_from: None,
                    loaded: Some(false),
                    title: None,
                },
            ],
            truncated: true,
        };
        let outcome = render_discovery_outcome(&listed, OutputMode::Human);
        assert_eq!(outcome.exit_code, ExitCode::Success);
        let human = outcome.stdout;
        assert!(human.starts_with("ID | CONTEXT | OUTPUT | SOURCE"));
        assert!(human.contains("big-model | 131.1K | 8.2K | endpoint"));
        // A hostile id cannot forge extra table columns in human output.
        assert!(human.contains("cold/model | - | - | endpoint"));
        // Cause-neutral: `truncated` fires for the OpenAI-compatible entry
        // cap, the native lanes' page/entry caps and the Ollama show budget
        // alike, so the note names no single cause.
        assert!(human.contains("note: the listing is truncated"));
        assert!(
            !human.contains("entry cap reached"),
            "the note must not name one cause among several: {human}"
        );
        let outcome = render_discovery_outcome(&listed, OutputMode::Json);
        let value: serde_json::Value =
            serde_json::from_str(&outcome.stdout).expect("single-line json");
        assert_eq!(value["status"], "listed");
        assert_eq!(value["server_kind"], "ollama");
        assert_eq!(value["http_status"], serde_json::Value::Null);
        assert_eq!(value["models"][0]["context_from"], "endpoint");
        assert_eq!(value["models"][0]["loaded"], true);
        assert_eq!(
            value["models"][1]["context_window_tokens"],
            serde_json::Value::Null
        );
        assert_eq!(value["truncated"], true);

        // An empty listed run says so, and stays exit 0.
        let empty = EndpointModelsListing {
            models: Vec::new(),
            truncated: false,
            server_kind: None,
            ..listed
        };
        let outcome = render_discovery_outcome(&empty, OutputMode::Human);
        assert_eq!(outcome.exit_code, ExitCode::Success);
        assert!(outcome.stdout.contains("the endpoint returned no models"));

        // Failures keep the structured row but exit 1.
        let auth = auth_listing(401);
        let outcome = render_discovery_outcome(&auth, OutputMode::Human);
        assert_eq!(outcome.exit_code, ExitCode::Failed);
        assert!(outcome.stdout.contains("status: auth_required"));
        assert!(outcome.stdout.contains("http_status: 401"));
        assert!(outcome.stdout.contains("--api-key-env V"));
        let transport_error = error_listing(None, Some("timeout"));
        let outcome = render_discovery_outcome(&transport_error, OutputMode::Human);
        assert_eq!(outcome.exit_code, ExitCode::Failed);
        assert!(outcome.stdout.contains("status: error"));
        assert!(outcome.stdout.contains("transport: timeout"));
        // The failure row's JSON shape matches the GUI's serialization.
        let value: serde_json::Value =
            serde_json::from_str(&render_discovery_outcome(&auth, OutputMode::Json).stdout)
                .expect("single-line json");
        assert_eq!(value["status"], "auth_required");
        assert_eq!(value["models"], serde_json::json!([]));
        assert_eq!(value["truncated"], false);
    }

    /// The `--json` flag overrides the global human mode for one invocation.
    #[test]
    fn discover_json_flag_forces_the_json_payload() {
        let outcome = discover(
            "http://user:pass@127.0.0.1:1",
            None,
            None,
            None,
            true,
            OutputMode::Human,
        )
        .expect("a completed discovery is a result, not a command failure");
        let value: serde_json::Value =
            serde_json::from_str(&outcome.stdout).expect("the --json payload parses");
        assert_eq!(value["status"], "error");
    }

    // -------------------------------------------------------------------
    // The injectable credential store. The app passes `&dyn
    // CredentialStore` into `save_model_inner`/`delete_model_inner` so the
    // lane is testable against something other than the OS keyring
    // (`RecordingCredentialStore` in the app's credential_store tests is the
    // same idea); the private generic command fns (`list`, `add`, `show`,
    // ...) are this module's spelling of that seam. These tests exercise
    // them with a recording store so the whole
    // credential lane (store, roll back, reveal, clear, delete) finally has
    // behavioural coverage — previously every call site inlined
    // `SystemCredentialStore`, so nothing could observe any of it without
    // touching the real keyring, which no test in this crate does.
    // -------------------------------------------------------------------

    /// A `CredentialStore` that answers `get` from an in-memory map, accepts
    /// every write, and records each operation in a log a test can assert on.
    /// The `fail_sets` / `keyring_unreachable` constructors below shape it
    /// into the two failure doubles the credential-lane tests need.
    struct RecordingStore {
        /// The SHARED backend state — what every process sees.
        state: std::sync::Mutex<std::collections::HashMap<(String, String), String>>,
        /// The PROCESS-LOCAL cache a plain `get` serves from, mirroring
        /// `SystemCredentialStore`'s VALUE_CACHE: `set`/`delete` and a
        /// cache-missing `get` populate it, a peer process's committed
        /// write does not. Without this boundary the double could not tell
        /// a cached read from an authoritative one, and a peer guard that
        /// calls `get` would look correct while being inert in production.
        cache: std::sync::Mutex<std::collections::HashMap<(String, String), Option<String>>>,
        log: std::sync::Mutex<Vec<String>>,
        fail_sets: bool,
        fail_gets: bool,
        fail_deletes: bool,
        keyring_unreachable: bool,
        /// A peer commit armed for the NEXT successful `set` on a given
        /// reference: it lands in the shared backend right after this
        /// call's own write, exactly where a concurrent writer's commit
        /// lands before this transaction's recovery hook runs.
        peer_after_set: std::sync::Mutex<Option<((String, String), String)>>,
        /// The same, but on ANY successful `set`: the add lane's rollback
        /// guard cannot pre-arm a reference because the record's id (and
        /// so its credential reference) is generated inside `add`.
        peer_after_any_set: std::sync::Mutex<Option<String>>,
        /// Count-based failure gates for the rollback pins (round-6
        /// review): the SEED `add` and the failing transaction's own write
        /// must SUCCEED (the commit fails later at the read-only data
        /// dir), and only the ROLLBACK's store op must fail — a plain
        /// `fail_sets`/`fail_gets` flag trips the seed or the rotation
        /// write first. The gate opens once `sets_done` has reached the
        /// configured count.
        fail_sets_from_set: std::sync::Mutex<Option<usize>>,
        fail_authoritative_from_set: std::sync::Mutex<Option<usize>>,
        /// One-shot variant (round-8 review P3): the FIRST authoritative read
        /// at or after the armed count fails, later reads succeed — stages a
        /// CAPTURE-read failure. Fail-closed capture makes a post-write
        /// capture-error arm CALLER-UNREACHABLE today (all callers refuse on
        /// a failed capture before any set); this fixture pins the refusal
        /// ordering (`search_set_capture_read_failure_refuses_the_write_before_any_
        /// keyring_effect`) rather than any post-write arm.
        fail_next_authoritative_from_set: std::sync::Mutex<Option<usize>>,
        sets_done: std::sync::Mutex<usize>,
    }

    impl RecordingStore {
        fn new() -> Self {
            Self {
                state: std::sync::Mutex::new(std::collections::HashMap::new()),
                cache: std::sync::Mutex::new(std::collections::HashMap::new()),
                log: std::sync::Mutex::new(Vec::new()),
                fail_sets: false,
                fail_gets: false,
                fail_deletes: false,
                keyring_unreachable: false,
                peer_after_set: std::sync::Mutex::new(None),
                peer_after_any_set: std::sync::Mutex::new(None),
                fail_sets_from_set: std::sync::Mutex::new(None),
                fail_authoritative_from_set: std::sync::Mutex::new(None),
                fail_next_authoritative_from_set: std::sync::Mutex::new(None),
                sets_done: std::sync::Mutex::new(0),
            }
        }

        /// One-shot authoritative-failure gate (round-8 review P3): true
        /// exactly once — the first `get_authoritative` once `sets_done` has
        /// reached the armed count — then disarms, so a later authoritative
        /// guard read succeeds after a capture-time failure.
        fn take_one_shot_authoritative_failure(&self) -> bool {
            let done = *self.sets_done.lock().unwrap_or_else(|p| p.into_inner());
            let mut gate = self
                .fail_next_authoritative_from_set
                .lock()
                .unwrap_or_else(|p| p.into_inner());
            match *gate {
                Some(after) if done >= after => {
                    *gate = None;
                    true
                }
                _ => false,
            }
        }

        /// Arms a peer commit for `reference`: the next successful `set`
        /// on it is immediately followed by a backend-only write of
        /// `value` — another process committing a newer secret for the same
        /// reference while THIS process's cache keeps answering its own
        /// write.
        // NOT #[cfg(unix)]-gated: the armed-peer cache-boundary contract
        // test below calls it on every target (the helper touches no unix
        // API; only the commit-failure STAGING is unix-only).
        fn arm_peer_commit_after_set(&self, reference: &CredentialReference, value: &str) {
            *self
                .peer_after_set
                .lock()
                .unwrap_or_else(|p| p.into_inner()) = Some((
                (reference.service.clone(), reference.account.clone()),
                value.to_owned(),
            ));
        }

        /// Arms a peer commit for the NEXT successful `set` on ANY
        /// reference — the add lane's rollback guard cannot pre-arm a
        /// reference the test never learns (the id is generated inside
        /// `add`); the peer landing after the add's own write is the same
        /// window the reference-targeted helper models for edit.
        #[cfg(unix)]
        fn arm_peer_commit_after_any_set(&self, value: &str) {
            *self
                .peer_after_any_set
                .lock()
                .unwrap_or_else(|p| p.into_inner()) = Some(value.to_owned());
        }

        /// A `RecordingStore` whose `get` fails from the first `get` on. Used
        /// to pin the Replace arm's previous-secret capture: a read error
        /// must refuse the overwrite up front instead of proceeding without
        /// a restore record.
        fn failing_gets() -> Self {
            Self {
                fail_gets: true,
                ..RecordingStore::new()
            }
        }

        /// A `RecordingStore` whose `set` fails from the first `set` on. Used to
        /// pin the rollback arms for failures that happen AFTER the old secret
        /// was destroyed by an overwrite — the only reachable "saved failed"
        /// ordering in `add`/`edit`/`search_set`, since their in-closure
        /// validations all run before any store write.
        fn failing_sets() -> Self {
            Self {
                fail_sets: true,
                ..RecordingStore::new()
            }
        }

        /// A `RecordingStore` whose `delete` fails from the first `delete`
        /// on. Used to pin the in-lock recovery REPORTING: a cleanup that
        /// fails inside the recovery hook must surface in the save error
        /// instead of being silently swallowed (round-36 review J P2 +
        /// zhuowp P2, round six).
        fn failing_deletes() -> Self {
            Self {
                fail_deletes: true,
                ..RecordingStore::new()
            }
        }

        /// `set` succeeds for the first `surviving` sets and fails from the
        /// `surviving + 1`-th on: the seed add and the failing
        /// transaction's own write succeed, the ROLLBACK's restore set
        /// fails (round-6 review — the edit lane's restore-arm surfacing
        /// pin).
        // unix-gated like its callers (REVIEW round-7: ungated here meant a
        // Windows dead-code warning; the sibling
        // `arm_peer_commit_after_any_set` is gated the same way).
        #[cfg(unix)]
        fn failing_sets_from_set(surviving: usize) -> Self {
            Self {
                fail_sets_from_set: std::sync::Mutex::new(Some(surviving + 1)),
                ..RecordingStore::new()
            }
        }

        /// `get_authoritative` succeeds until `sets_done` reaches
        /// `after_sets`, then fails: the seeding transaction and the
        /// capture read succeed, the failing transaction's own write
        /// succeeds, and the ROLLBACK's guard read fails (round-6 review —
        /// the skipped-guard surfacing pin). (Round-8: a truncated duplicate
        /// paragraph that used to follow this one was removed — an editing
        /// leftover, not a second contract.)
        // unix-gated like its callers (REVIEW round-7; see
        // `failing_sets_from_set`).
        #[cfg(unix)]
        fn failing_guard_reads_after_set(after_sets: usize) -> Self {
            Self {
                fail_authoritative_from_set: std::sync::Mutex::new(Some(after_sets)),
                ..RecordingStore::new()
            }
        }

        /// One-shot variant (round-8 review P3): the FIRST authoritative read
        /// at or after the Nth `set` fails and later reads succeed — stages a
        /// CAPTURE-read failure. Fail-closed capture ?-aborts before any set,
        /// so this fixture pins the pre-write refusal ordering
        /// (`search_set_capture_read_failure_refuses_the_write_
        /// before_any_keyring_effect`). The persistent
        /// `failing_guard_reads_after_set` gate cannot stage a capture
        /// failure: its open gate fails the peer-guard read too, and
        /// `restore_credential_after_failed_commit`'s peer-check clause takes
        /// precedence. unix-gated like its callers (the staging needs a
        /// read-only data dir).
        #[cfg(unix)]
        fn failing_capture_read_after_set(after_sets: usize) -> Self {
            Self {
                fail_next_authoritative_from_set: std::sync::Mutex::new(Some(after_sets)),
                ..RecordingStore::new()
            }
        }

        /// A store in the state an unreachable OS keyring produces: reads MISS
        /// (the file fallback answers "absent" — the secret itself sits in the
        /// keyring this process cannot reach) while
        /// [`CredentialStore::os_keyring_unreachable`] reports that ambiguity.
        /// `SystemCredentialStore` reaches exactly this state after its keyring
        /// probe fails; the double makes it hermetic for the honest-resolver
        /// pins below.
        fn unreachable_keyring() -> Self {
            Self {
                keyring_unreachable: true,
                ..RecordingStore::new()
            }
        }

        fn entries(&self) -> Vec<String> {
            let state = self.state.lock().unwrap_or_else(|p| p.into_inner());
            state.values().cloned().collect()
        }

        /// Whether the count-based authoritative-read gate has opened (see
        /// `failing_guard_reads_after_set`).
        fn authoritative_gate_open(&self) -> bool {
            let done = *self.sets_done.lock().unwrap_or_else(|p| p.into_inner());
            self.fail_authoritative_from_set
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .is_some_and(|after| done >= after)
        }

        fn operations(&self) -> Vec<String> {
            self.log.lock().unwrap_or_else(|p| p.into_inner()).clone()
        }
    }

    impl CredentialStore for RecordingStore {
        /// Authoritative read: the SHARED backend, bypassing (and then
        /// refreshing) this process's cache — the lane the transactional
        /// capture and the peer guards must use. Fidelity note: production
        /// `SystemCredentialStore::get_authoritative` SKIPS the cache
        /// write-back when a bypass read answers `Ok(None)` while the OS
        /// keyring is unreachable (the preserve rule); this double always
        /// refreshes. No current pin enters that state, and the
        /// cache-boundary contract test below keeps the leak direction
        /// observable.
        fn get_authoritative(
            &self,
            reference: &CredentialReference,
        ) -> Result<Option<String>, CredentialError> {
            self.log
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .push(format!(
                    "get_authoritative:{}/{}",
                    reference.service, reference.account
                ));
            if self.fail_gets
                || self.authoritative_gate_open()
                || self.take_one_shot_authoritative_failure()
            {
                return Err(CredentialError::new("keyring unavailable".to_owned()));
            }
            let key = (reference.service.clone(), reference.account.clone());
            let value = self
                .state
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .get(&key)
                .cloned();
            self.cache
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .insert(key, value.clone());
            Ok(value)
        }

        fn get(&self, reference: &CredentialReference) -> Result<Option<String>, CredentialError> {
            self.log
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .push(format!("get:{}/{}", reference.service, reference.account));
            if self.fail_gets {
                return Err(CredentialError::new("keyring unavailable".to_owned()));
            }
            let key = (reference.service.clone(), reference.account.clone());
            if let Some(cached) = self
                .cache
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .get(&key)
                .cloned()
            {
                return Ok(cached);
            }
            let value = self
                .state
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .get(&key)
                .cloned();
            self.cache
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .insert(key, value.clone());
            Ok(value)
        }

        fn set(&self, reference: &CredentialReference, value: &str) -> Result<(), CredentialError> {
            let sets_done = {
                let mut done = self.sets_done.lock().unwrap_or_else(|p| p.into_inner());
                *done += 1;
                *done
            };
            let gate_open = self
                .fail_sets_from_set
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .is_some_and(|from| sets_done >= from);
            if self.fail_sets || gate_open {
                return Err(CredentialError::new("keyring unavailable".to_owned()));
            }
            self.log
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .push(format!(
                    "set:{}/{}={}",
                    reference.service, reference.account, value
                ));
            let key = (reference.service.clone(), reference.account.clone());
            self.state
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .insert(key.clone(), value.to_owned());
            self.cache
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .insert(key.clone(), Some(value.to_owned()));
            // An armed peer commits straight into the shared backend: this
            // process's cache keeps answering its own write, exactly like
            // the real store under a concurrent writer.
            let armed = self
                .peer_after_set
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .take();
            if let Some((peer_key, peer_value)) = armed
                && peer_key == key
            {
                self.state
                    .lock()
                    .unwrap_or_else(|p| p.into_inner())
                    .insert(key.clone(), peer_value);
            }
            let armed_any = self
                .peer_after_any_set
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .take();
            if let Some(peer_value) = armed_any {
                self.state
                    .lock()
                    .unwrap_or_else(|p| p.into_inner())
                    .insert(key, peer_value);
            }
            Ok(())
        }

        fn delete(&self, reference: &CredentialReference) -> Result<(), CredentialError> {
            self.log
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .push(format!(
                    "delete:{}/{}",
                    reference.service, reference.account
                ));
            if self.fail_deletes {
                return Err(CredentialError::new("keyring unavailable".to_owned()));
            }
            let key = (reference.service.clone(), reference.account.clone());
            self.state
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .remove(&key);
            self.cache
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .remove(&key);
            Ok(())
        }

        fn os_keyring_unreachable(&self, _reference: &CredentialReference) -> bool {
            self.keyring_unreachable
        }
    }

    /// Sets one environment variable for one test and restores it on drop.
    /// Assumes the caller already holds `ENV_LOCK` (each env-steering test
    /// takes it itself), so constructing one `TempHome` THEN a `TempEnv`
    /// (the common order) works with a single lock acquisition.
    struct TempEnv(&'static str, Option<std::ffi::OsString>);

    impl TempEnv {
        fn set(name: &'static str, value: &str) -> Self {
            let previous = std::env::var_os(name);
            unsafe { std::env::set_var(name, value) };
            Self(name, previous)
        }

        fn unset(name: &'static str) -> Self {
            let previous = std::env::var_os(name);
            // SAFETY: ENV_LOCK held by every caller; env mutations are serialized.
            unsafe { std::env::remove_var(name) };
            Self(name, previous)
        }
    }

    impl Drop for TempEnv {
        fn drop(&mut self) {
            match self.1.take() {
                Some(value) => unsafe { std::env::set_var(self.0, value) },
                None => unsafe { std::env::remove_var(self.0) },
            }
        }
    }

    /// Adds one model through the real `add` lane with these tests' common
    /// defaults (`ModelPreset::Deepseek`, no sizing fields or metadata,
    /// human output) and returns the new id printed on stdout. `model` stays
    /// a parameter because two fixtures pin the wire model their site
    /// actually passes.
    fn add_model(
        store: &RecordingStore,
        name: &str,
        model: &str,
        base_url: &str,
        key: Option<&str>,
    ) -> String {
        let outcome = add(
            store,
            AddModel {
                preset: ModelPreset::Deepseek,
                name: name.to_owned(),
                model: model.to_owned(),
                base_url: base_url.to_owned(),
                api_key_env: key.map(str::to_owned),
                api_key_stdin: false,
                context_window: None,
                max_output: None,
                reasoning_effort: None,
                metadata: ModelMetadata::default(),
                set_active: false,
            },
            OutputMode::Human,
        )
        .expect("add succeeds");
        outcome
            .stdout
            .strip_prefix("id: ")
            .expect("prints the new id")
            .trim()
            .to_owned()
    }

    /// Edits one model's credential through the real `edit` lane with these
    /// tests' common defaults (no field changes, no stdin, no activation,
    /// human output). `clear` doubles as the destructive `--yes`
    /// acknowledgment, exactly as every site pairs them.
    fn edit_credential(
        store: &RecordingStore,
        id: &str,
        api_key_env: Option<&str>,
        clear: bool,
    ) -> Result<CliOutcome, CliError> {
        edit(
            store,
            EditModel {
                id: id.to_owned(),
                changes: Box::new(ModelEdit::default()),
                api_key_env: api_key_env.map(str::to_owned),
                api_key_stdin: false,
                clear_api_key: clear,
                yes: clear,
                set_active: false,
            },
            OutputMode::Human,
        )
    }

    /// Sets (or clears) one search provider's key through the real
    /// `search_set` lane with these tests' common defaults (Metaso, human
    /// output). `clear` doubles as the destructive `--yes` acknowledgment,
    /// exactly as every site pairs them.
    fn search_set_key(
        store: &RecordingStore,
        api_key_env: Option<&str>,
        clear: bool,
    ) -> Result<CliOutcome, CliError> {
        search_set(
            store,
            SearchProvider::Metaso,
            &api_key_env.map(str::to_owned),
            clear,
            clear,
            OutputMode::Human,
        )
    }

    /// `add` stores the secret trimmed, `show --reveal-key` reads it back
    /// through the same seam, `edit --clear-api-key` deletes it after the
    /// commit, and the persisted model is marked missing, not configured.
    #[test]
    fn credential_lane_stores_reveals_and_clears_through_the_injected_store() {
        let _env_lock = ENV_LOCK.lock().unwrap_or_else(|p| p.into_inner());
        let _home = TempHome::new("lane");
        let _key = TempEnv::set("MODELS_UNIT_TEST_KEY", "sk-lane\n");
        let store = RecordingStore::new();

        let id = add_model(
            &store,
            "Lane",
            "deepseek-v4-pro",
            "https://api.deepseek.com",
            Some("MODELS_UNIT_TEST_KEY"),
        );
        // Stored trimmed (the trailing newline must not survive
        // `secret_for_storage`), exactly one entry.
        assert_eq!(store.entries(), vec!["sk-lane".to_owned()]);
        assert_eq!(
            UserPrefs::load()
                .model_by_id(&id)
                .expect("model persisted")
                .credential_state,
            CredentialState::Configured,
            "a stored secret must mark the model configured"
        );

        // show --reveal-key reads back through the same injected store.
        let outcome = show(&store, &id, true, OutputMode::Human).expect("show succeeds");
        assert!(
            outcome.stdout.contains("api_key: sk-lane"),
            "reveal must read through the injected store: {}",
            outcome.stdout
        );
        assert!(
            outcome.stdout.contains("api_key_source: credential_store"),
            "and name the store as its source: {}",
            outcome.stdout
        );

        // clear: the keyring delete runs after the commit, through the seam.
        let outcome = edit_credential(&store, &id, None, true).expect("edit succeeds");
        assert_eq!(outcome.exit_code, ExitCode::Success);
        assert!(
            store
                .operations()
                .iter()
                .any(|op| op.starts_with("delete:")),
            "the clear path must delete through the injected store: {:?}",
            store.operations()
        );
        assert!(store.entries().is_empty(), "the key must be gone");
        assert_eq!(
            UserPrefs::load()
                .model_by_id(&id)
                .expect("model kept")
                .credential_state,
            CredentialState::Missing,
            "the cleared model must be marked missing, not configured"
        );
    }

    /// Effective-mode contract (review P2): the desktop stores an explicit
    /// Auto lane default as the `*_auto` companion flag with a None legacy
    /// value. The CLI getter must report the effective value (not the stale
    /// legacy spelling), and EVERY legacy write - including the `none` clear
    /// - must clear the companion, so a retained stale flag can no longer
    /// mask the CLI's choice when the desktop reloads and resolves the pair.
    #[test]
    fn mode_default_reads_and_writes_follow_the_effective_contract() {
        let _env_lock = ENV_LOCK.lock().unwrap_or_else(|p| p.into_inner());
        let _home = TempHome::new("mode-contract");

        // Desktop-selected Auto on both lanes: the exact settings.json shape
        // the desktop's `set_mode_default` pair contract produces.
        UserPrefs::update_transaction(|prefs| {
            prefs.code_permission.last_mode = None;
            prefs.code_permission.last_mode_auto = true;
            prefs.mode_defaults.work = None;
            prefs.mode_defaults.work_auto = true;
            Ok(())
        })
        .expect("seed desktop auto flags");

        // Getter reports the effective value, not the stale legacy None.
        let store = RecordingStore::new();
        for key in [
            SettingsKey::CodePermissionLastMode,
            SettingsKey::ModeDefaultsWork,
        ] {
            let outcome =
                settings_get(&store, Some(key), OutputMode::Human).expect("auto get succeeds");
            assert!(
                outcome.stdout.contains("auto"),
                "{key:?} must report the companion Auto, got: {}",
                outcome.stdout
            );
        }

        // Desktop Auto -> CLI choice -> reload: a legacy write stores the
        // value AND clears the companion, so the reloaded effective mode is
        // the CLI's choice, not the seeded Auto.
        settings_set(
            SettingsKey::CodePermissionLastMode,
            SettingsValue::Mode(Some(SerializableMode::Yolo)),
            OutputMode::Human,
        )
        .expect("yolo set succeeds");
        let prefs = UserPrefs::load();
        assert_eq!(
            prefs.code_permission.last_mode,
            Some(SerializableMode::Yolo),
            "the legacy value must carry the CLI choice"
        );
        assert!(
            !prefs.code_permission.last_mode_auto,
            "the companion flag must clear on a legacy choice - a retained flag would mask \
             this write on the desktop"
        );
        let outcome = settings_get(
            &store,
            Some(SettingsKey::CodePermissionLastMode),
            OutputMode::Human,
        )
        .expect("post-set get succeeds");
        assert!(
            outcome.stdout.contains("yolo") && !outcome.stdout.contains("auto"),
            "the getter must report the CLI's choice after the write: {}",
            outcome.stdout
        );

        // The `none` clear follows the same contract.
        settings_set(
            SettingsKey::ModeDefaultsWork,
            SettingsValue::Mode(None),
            OutputMode::Human,
        )
        .expect("none set succeeds");
        let prefs = UserPrefs::load();
        assert_eq!(prefs.mode_defaults.work, None);
        assert!(
            !prefs.mode_defaults.work_auto,
            "the work companion must clear on the none clear too"
        );

        // `auto` itself stores as the pair (None legacy + companion), never
        // the literal in the legacy field - the settings.json lane vocabulary
        // must stay readable by pre-tri-mode binaries.
        settings_set(
            SettingsKey::ModeDefaultsWork,
            SettingsValue::Mode(Some(SerializableMode::Auto)),
            OutputMode::Human,
        )
        .expect("auto set succeeds");
        let prefs = UserPrefs::load();
        assert_eq!(prefs.mode_defaults.work, None, "legacy field stays None");
        assert!(prefs.mode_defaults.work_auto, "the companion carries Auto");
        let outcome = settings_get(
            &store,
            Some(SettingsKey::ModeDefaultsWork),
            OutputMode::Human,
        )
        .expect("auto re-get succeeds");
        assert!(
            outcome.stdout.contains("auto"),
            "the getter must report auto after an auto write: {}",
            outcome.stdout
        );
    }

    /// zhuowp 16:53Z P2 #3: the CLI `settings set` lane-default writes must
    /// honor the same downgrade-durable contract as the desktop
    /// `set_mode_default`: a desktop-created Auto choice lives in the
    /// `_lane_mode_defaults.json` sidecar as well as the settings flag, and
    /// `SessionStore::from_paths` overlays the sidecar at boot. A CLI write
    /// that only touched settings.json left the sidecar Auto bit standing,
    /// so the CLI reported Plan/Yolo while the restarted desktop still
    /// resolved the old Auto default. Both lanes must now update the pair
    /// inside one recoverable transaction.
    #[test]
    fn cli_lane_default_writes_update_the_durable_sidecar_and_desktop_reload() {
        let _env_lock = ENV_LOCK.lock().unwrap_or_else(|p| p.into_inner());
        let _home = TempHome::new("desktop-cli-sidecar");

        // Desktop-created Auto default on both lanes: this drives the real
        // desktop `SessionStore::set_mode_default` pair so the settings flags
        // and the `_lane_mode_defaults.json` sidecar are exactly what a GUI
        // Auto choice leaves behind.
        let sidecar = _home.join("sessions").join("_lane_mode_defaults.json");
        let desktop = pinvou3_lib::features::sessions::SessionStore::boot()
            .expect("desktop boot for seeding");
        desktop
            .set_mode_default(ModeLane::Work, SerializableMode::Auto)
            .expect("desktop work Auto");
        desktop
            .set_mode_default(ModeLane::Code, SerializableMode::Auto)
            .expect("desktop code Auto");
        assert_eq!(
            desktop.mode_defaults().work,
            Some(SerializableMode::Auto),
            "precondition: the desktop saved work Auto"
        );
        assert_eq!(
            desktop.mode_defaults().code,
            Some(SerializableMode::Auto),
            "precondition: the desktop saved code Auto"
        );
        let seeded_sidecar: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&sidecar).expect("seeded sidecar"))
                .expect("seeded sidecar parses");
        assert_eq!(
            seeded_sidecar["work_auto"],
            serde_json::json!(true),
            "precondition: desktop Auto wrote the durable sidecar: {seeded_sidecar}"
        );
        assert_eq!(
            seeded_sidecar["last_mode_auto"],
            serde_json::json!(true),
            "precondition: desktop Auto wrote the code durable sidecar: {seeded_sidecar}"
        );
        drop(desktop);

        // CLI non-Auto choices must clear the sidecar keys as well as the
        // settings companions; otherwise the desktop boot overlay resurrects
        // Auto over the CLI's Plan/Yolo.
        settings_set(
            SettingsKey::ModeDefaultsWork,
            SettingsValue::Mode(Some(SerializableMode::Plan)),
            OutputMode::Human,
        )
        .expect("cli work plan");
        settings_set(
            SettingsKey::CodePermissionLastMode,
            SettingsValue::Mode(Some(SerializableMode::Yolo)),
            OutputMode::Human,
        )
        .expect("cli code yolo");
        let overlay: serde_json::Value = if sidecar.exists() {
            serde_json::from_str(&std::fs::read_to_string(&sidecar).expect("read sidecar"))
                .expect("sidecar parses")
        } else {
            serde_json::json!({})
        };
        assert!(
            overlay.get("work_auto").is_none() && overlay.get("last_mode_auto").is_none(),
            "CLI non-Auto writes must remove both lane sidecar keys: {overlay}"
        );
        let reloaded = pinvou3_lib::features::sessions::SessionStore::boot()
            .expect("desktop reload after cli non-Auto choices");
        assert_eq!(
            reloaded.mode_defaults().work,
            Some(SerializableMode::Plan),
            "desktop reload must see the CLI's work Plan, not the old Auto"
        );
        assert_eq!(
            reloaded.mode_defaults().code,
            Some(SerializableMode::Yolo),
            "desktop reload must see the CLI's code Yolo, not the old Auto"
        );
        drop(reloaded);

        // CLI Auto writes the durable sidecar key back so a later old-binary
        // whole-document save cannot drop the choice, and desktop reload sees
        // Auto while the other lane keeps its CLI value.
        settings_set(
            SettingsKey::ModeDefaultsWork,
            SettingsValue::Mode(Some(SerializableMode::Auto)),
            OutputMode::Human,
        )
        .expect("cli work auto");
        let overlay: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&sidecar).expect("read sidecar"))
                .expect("sidecar parses");
        assert_eq!(
            overlay["work_auto"],
            serde_json::json!(true),
            "CLI Auto work choice must write the durable sidecar key: {overlay}"
        );
        assert!(
            overlay.get("last_mode_auto").is_none(),
            "the code lane's sidecar key stays cleared: {overlay}"
        );
        let reloaded_auto = pinvou3_lib::features::sessions::SessionStore::boot()
            .expect("desktop reload after cli Auto choice");
        assert_eq!(
            reloaded_auto.mode_defaults().work,
            Some(SerializableMode::Auto),
            "desktop reload must see the CLI's explicit Auto"
        );
        assert_eq!(
            reloaded_auto.mode_defaults().code,
            Some(SerializableMode::Yolo),
            "the untouched code lane keeps Yolo"
        );
        drop(reloaded_auto);

        // CLI `none` clear follows the same contract: no companion flag and no
        // sidecar key, so a desktop reload resolves "never chosen" instead of
        // resurrecting Auto.
        settings_set(
            SettingsKey::ModeDefaultsWork,
            SettingsValue::Mode(None),
            OutputMode::Human,
        )
        .expect("cli work none");
        let overlay: serde_json::Value = if sidecar.exists() {
            serde_json::from_str(&std::fs::read_to_string(&sidecar).expect("read sidecar"))
                .expect("sidecar parses")
        } else {
            serde_json::json!({})
        };
        assert!(
            overlay.get("work_auto").is_none(),
            "CLI none clear must remove the work sidecar key: {overlay}"
        );
        assert!(
            !UserPrefs::load().mode_defaults.work_auto,
            "CLI none clear must also clear the settings companion"
        );
        let reloaded_clear = pinvou3_lib::features::sessions::SessionStore::boot()
            .expect("desktop reload after cli none clear");
        assert_eq!(
            reloaded_clear.mode_defaults().work,
            None,
            "desktop reload must observe the cleared work default"
        );
    }

    /// zhuowp 20:06Z P2: a legacy `mode_defaults.design` value folds into the
    /// work mirror at desktop startup when work is empty. A CLI clear of the
    /// work default must retire that fold source (and keep it retired across
    /// desktop reload), otherwise the desktop startup resurrects the legacy
    /// Design value while the CLI reported the default clear.
    #[test]
    fn cli_work_clear_retires_legacy_design_default_across_desktop_reload() {
        let _env_lock = ENV_LOCK.lock().unwrap_or_else(|p| p.into_inner());
        let _home = TempHome::new("legacy-design-clear");
        std::fs::write(
            _home.join("settings.json"),
            r#"{ "mode_defaults": { "design": "plan" } }"#,
        )
        .expect("seed legacy design settings");

        // Precondition: desktop startup folds the legacy design value into
        // the work mirror while work is empty.
        let booted = pinvou3_lib::features::sessions::SessionStore::boot()
            .expect("initial desktop boot folds legacy design");
        assert_eq!(
            booted.mode_defaults().work,
            Some(SerializableMode::Plan),
            "precondition: legacy design folds into work"
        );
        drop(booted);

        settings_set(
            SettingsKey::ModeDefaultsWork,
            SettingsValue::Mode(None),
            OutputMode::Human,
        )
        .expect("cli work none");
        let prefs = UserPrefs::load();
        assert_eq!(prefs.mode_defaults.work, None);
        assert!(!prefs.mode_defaults.work_auto);
        assert_eq!(
            prefs.mode_defaults.design, None,
            "explicit work write must retire the legacy design fold source"
        );

        let reloaded = pinvou3_lib::features::sessions::SessionStore::boot()
            .expect("desktop reload after legacy-design clear");
        assert_eq!(
            reloaded.mode_defaults().work,
            None,
            "the explicit clear must survive desktop reload instead of folding legacy design back"
        );
    }

    /// Round-20 review finding (M1): the `--clear-api-key` deletion lane used
    /// to synthesize a `model:{id}` reference when the model had no stored
    /// `credential_ref` (`or_else(|| Some(updated.credential_reference()))`),
    /// then called the keyring's `delete` on it after the commit. A
    /// never-configured model has no keyring entry, and deleting a
    /// never-written reference errors on most keyrings — a spurious warning
    /// for a no-op — and through `execute` that delete reached the REAL OS
    /// keyring. The lane now gates exactly like `models remove` and
    /// `search set --clear` (stored `credential_ref` only, no fallback).
    /// Red-style: against the pre-fix code this test fails, because the
    /// injected store records a `delete:` for a model that never stored
    /// anything under any reference.
    #[test]
    fn edit_clear_without_a_stored_reference_never_deletes_from_the_keyring() {
        let _env_lock = ENV_LOCK.lock().unwrap_or_else(|p| p.into_inner());
        let _home = TempHome::new("edit-clear-no-ref");
        let store = RecordingStore::new();

        // A model added without a key: nothing is ever written, so
        // `credential_ref` stays None (`apply_new_model_credential` runs
        // `mark_missing` without touching the store).
        let id = add_model(
            &store,
            "NoKey",
            "deepseek-v4-pro",
            "https://api.deepseek.com",
            None,
        );
        assert!(
            UserPrefs::load()
                .model_by_id(&id)
                .expect("model persisted")
                .credential_ref
                .is_none(),
            "the fixture must be a model with no stored credential reference"
        );
        assert!(
            store.operations().is_empty(),
            "a keyless add must not touch the store: {:?}",
            store.operations()
        );

        // clear with --yes through the same seam: the command succeeds, the
        // prefs record flips to missing, and the store sees NO operation —
        // in particular no `delete:` against a synthesized reference.
        let outcome = edit_credential(&store, &id, None, true).expect("edit succeeds");
        assert_eq!(outcome.exit_code, ExitCode::Success);
        // Round-42 review: no stored reference → nothing was cleared, so the
        // receipt says `unchanged` (the search lane's doctrine) instead of a
        // success-shaped no-op `cleared`.
        assert!(
            outcome.stdout.contains("credential: unchanged"),
            "a keyless model's clear must report unchanged, not cleared: {}",
            outcome.stdout
        );
        assert!(
            store.operations().is_empty(),
            "a model without a stored credential_ref must never issue a keyring delete: {:?}",
            store.operations()
        );
        assert_eq!(
            UserPrefs::load()
                .model_by_id(&id)
                .expect("model kept")
                .credential_state,
            CredentialState::Missing,
            "the cleared model must be marked missing, not configured"
        );
    }

    /// Occupied-identity conflict (r7 review P2): an `add` with an explicit
    /// key that lands on an identity an existing record already holds is a
    /// conflict — the stored record the caller did not select must keep its
    /// name and record count, and the keyring must be untouched (the error
    /// fires BEFORE any credential effect).
    #[test]
    fn keyed_add_to_an_occupied_identity_conflicts_without_side_effects() {
        let _env_lock = ENV_LOCK.lock().unwrap_or_else(|p| p.into_inner());
        let _home = TempHome::new("add-occupied-conflict");
        let _first = TempEnv::set("MODELS_UNIT_TEST_KEY", "sk-original");
        let store = RecordingStore::new();
        let id = add_model(
            &store,
            "Keep",
            "M",
            "https://api.deepseek.com",
            Some("MODELS_UNIT_TEST_KEY"),
        );

        let _second = TempEnv::set("MODELS_UNIT_TEST_KEY", "sk-intruder");
        let outcome = add(
            &store,
            AddModel {
                preset: ModelPreset::Deepseek,
                name: "Intruder".to_owned(),
                model: "M".to_owned(),
                base_url: "https://api.deepseek.com".to_owned(),
                api_key_env: Some("MODELS_UNIT_TEST_KEY".to_owned()),
                api_key_stdin: false,
                context_window: None,
                max_output: None,
                reasoning_effort: None,
                metadata: ModelMetadata::default(),
                set_active: false,
            },
            OutputMode::Human,
        );
        let error = outcome.expect_err("a keyed add onto an occupied identity must conflict");
        assert!(
            // Round-7 review: assert the EMBEDDED id, not just the prefix —
            // a mutant substituting a constant wrong id stays green under a
            // prefix-only assertion.
            error.message.contains(&format!("already exists (id {id})")),
            "the error must name the conflict: {}",
            error.message
        );
        let prefs = UserPrefs::load();
        let kept = prefs.model_by_id(&id).expect("the stored record survives");
        assert_eq!(kept.name, "Keep", "the stored record must be untouched");
        assert_eq!(
            prefs.advanced.saved_models.len(),
            2,
            "no second record appended (the suite default deepseek-flash is the other)"
        );
        assert!(
            store
                .operations()
                .iter()
                .filter(|op| op.starts_with("set:"))
                .count()
                == 1,
            "exactly the first add's keyring write may exist: {:?}",
            store.operations()
        );
    }

    /// The rollback `add` documents: a save that fails AFTER the secret was
    /// stored must delete the just-stored secret. The in-closure validations
    /// (`require_known_vision_model`, the store write itself) all run BEFORE
    /// `apply_new_model_credential` stores, so the only reachable
    /// "stored, then failed" ordering is a COMMIT failure in
    /// `UserPrefs::update_transaction`'s `save_unlocked`.
    ///
    /// Only the commit is broken; the READ stays authoritative (a parseable
    /// settings.json), so the degraded-read gate lets the closure run and
    /// store the secret first:
    ///  - unix: a read-only data dir fails the atomic write's staging
    ///    (`create_new` tmp file) while settings.json stays readable;
    ///  - windows: `ReplaceFileW` refuses to replace a read-only target
    ///    (ERROR_ACCESS_DENIED), the replace state machine converges back to
    ///    the old file and `atomic_write` reports the failure.
    /// Both arms therefore pin the headline path on Windows too, where the
    /// chmod-only rotation/conversion fixtures below cannot run.
    #[test]
    fn add_rollback_deletes_the_orphaned_secret() {
        let _env_lock = ENV_LOCK.lock().unwrap_or_else(|p| p.into_inner());
        let home = TempHome::new("add-rollback");
        let _key = TempEnv::set("MODELS_UNIT_TEST_KEY", "sk-rollback");
        let store = RecordingStore::new();
        let settings = home.join("settings.json");
        std::fs::write(&settings, "{}").expect("seed an authoritative settings file");
        // The lock file must exist BEFORE the commit is broken: on unix a
        // non-writable data dir would fail the lock ACQUISITION instead —
        // before the closure, with nothing stored and nothing to roll back.
        std::fs::File::create(home.join("settings.json.lock"))
            .expect("pre-create the settings lock file");

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            std::fs::set_permissions(&*home, std::fs::Permissions::from_mode(0o555))
                .expect("make the data dir read-only");
        }
        // Probe that the read-only mode actually blocks writes before
        // trusting the fixture: a root/CAP_DAC_OVERRIDE host would otherwise
        // make the add succeed and turn the expect_err below into a panic
        // instead of an honest skip (the GUI pins' convention).
        #[cfg(unix)]
        let fault_induced = std::fs::write(home.join(".persist-fault-probe"), b"x").is_err();
        // The original permissions are kept so the cleanup can restore them: a
        // read-only file cannot be deleted on Windows (ERROR_ACCESS_DENIED),
        // and the scratch cleanup would fail on it as well.
        #[cfg(not(unix))]
        let original_permissions = std::fs::metadata(&settings)
            .expect("settings metadata")
            .permissions();
        #[cfg(not(unix))]
        {
            let mut permissions = original_permissions.clone();
            permissions.set_readonly(true);
            std::fs::set_permissions(&settings, permissions).expect("make settings.json read-only");
        }

        let result = add(
            &store,
            AddModel {
                preset: ModelPreset::Deepseek,
                name: "Roll".to_owned(),
                model: "M".to_owned(),
                base_url: "https://api.deepseek.com".to_owned(),
                api_key_env: Some("MODELS_UNIT_TEST_KEY".to_owned()),
                api_key_stdin: false,
                context_window: None,
                max_output: None,
                reasoning_effort: None,
                metadata: ModelMetadata::default(),
                set_active: false,
            },
            OutputMode::Human,
        );

        // Restore write access first so `TempHome`'s cleanup can delete.
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            std::fs::set_permissions(&*home, std::fs::Permissions::from_mode(0o755))
                .expect("restore the data dir");
        }
        // Nothing reads settings.json after the failed add, and a read-only
        // file cannot be deleted on Windows - restore the original
        // permissions before dropping it, or the scratch cleanup fails too.
        #[cfg(not(unix))]
        {
            std::fs::set_permissions(&settings, original_permissions)
                .expect("restore the settings file permissions");
            std::fs::remove_file(&settings).expect("drop the settings file");
        }

        #[cfg(unix)]
        if !fault_induced {
            eprintln!("skipping persist-fault test: chmod read-only not enforced on this host");
            return;
        }
        let error = result.expect_err("must fail: the settings commit fails");
        assert_eq!(error.exit_code(), ExitCode::Failed);
        assert!(
            error.message.contains("save settings failed"),
            "the failure must be the prefs COMMIT, not a pre-write refusal: {}",
            error.message
        );
        let operations = store.operations();
        let set_index = operations
            .iter()
            .position(|op| op.starts_with("set:"))
            .expect(
                "the fixture must store the secret BEFORE the commit fails, \
                 or the rollback below is never exercised",
            );
        // The delete must come AFTER the set it undoes: index order pins
        // the documented store → commit-failure → recovery-hook sequence,
        // not merely two unrelated operations somewhere in the log.
        let delete_index = operations
            .iter()
            .position(|op| op.starts_with("delete:"))
            .expect("the failed commit must delete the secret this call wrote");
        assert!(
            set_index < delete_index,
            "the rollback delete must run after the store write it undoes: \
             {operations:?}"
        );
        assert!(
            store.entries().is_empty(),
            "no credential may outlive the failed add: {:?}",
            store.entries()
        );
    }

    /// The `add` lane's commit-failure rollback is PEER-GUARDED: a
    /// concurrent writer that committed ITS OWN secret for the same
    /// reference inside the window must keep it (the former helper was
    /// already peer-guarded; this pins the consolidated shared-restore path,
    /// most visibly on the stock conversion path where the rollback
    /// reference is the RETAINED stock id ("default"), a reference another
    /// process can legitimately own).
    ///
    /// The fixture converts the synthesized stock row, so the written
    /// reference is the deterministic `model:default` (a fresh add mints a
    /// random id, which no peer commit could be armed against), and the
    /// commit is broken the way the sibling `add` rollback fixture breaks
    /// it: a read-only data dir, with the lock file pre-created so the
    /// failure lands on the COMMIT and not on the lock acquisition.
    #[test]
    #[cfg(unix)]
    fn add_rollback_leaves_a_peer_committed_secret_alone() {
        use std::os::unix::fs::PermissionsExt as _;

        let _env_lock = ENV_LOCK.lock().unwrap_or_else(|p| p.into_inner());
        let home = TempHome::new("add-rollback-peer-guard");
        let _key = TempEnv::set("MODELS_UNIT_TEST_KEY", "sk-writer-a");
        let store = RecordingStore::new();
        let settings = home.join("settings.json");
        std::fs::write(&settings, "{}").expect("seed an authoritative settings file");
        // The lock file must exist BEFORE the commit is broken: on unix a
        // non-writable data dir would fail the lock ACQUISITION instead —
        // before the closure, with nothing stored and nothing to roll back.
        std::fs::File::create(home.join("settings.json.lock"))
            .expect("pre-create the settings lock file");

        // The synthesized stock row is active, so the add below CONVERTS it
        // and retains its id "default" — the deterministic reference the
        // rollback addresses.
        let preset = ModelPreset::default();
        UserPrefs::load();
        let _earlier = add_model(
            &store,
            "Earlier",
            "earlier-model",
            "http://127.0.0.1:9/v1",
            None,
        );
        assert_eq!(
            UserPrefs::load().advanced.active_model_id.as_deref(),
            Some("default"),
            "fixture: the synthesized stock row starts active"
        );

        // A concurrent writer commits its own secret for the same reference
        // right after this transaction's write, before the commit fails.
        store.arm_peer_commit_after_set(&CredentialReference::for_model("default"), "sk-peer");

        std::fs::set_permissions(&*home, std::fs::Permissions::from_mode(0o555))
            .expect("make the data dir read-only");
        let fault_induced = std::fs::write(home.join(".persist-fault-probe"), b"x").is_err();
        let result = add(
            &store,
            AddModel {
                preset,
                name: "Writer A".to_owned(),
                model: preset.default_model().to_owned(),
                base_url: preset.default_base_url().to_owned(),
                api_key_env: Some("MODELS_UNIT_TEST_KEY".to_owned()),
                api_key_stdin: false,
                context_window: None,
                max_output: None,
                reasoning_effort: None,
                metadata: ModelMetadata::default(),
                set_active: false,
            },
            OutputMode::Human,
        );
        std::fs::set_permissions(&*home, std::fs::Permissions::from_mode(0o755))
            .expect("restore the data dir");
        if !fault_induced {
            eprintln!("skipping persist-fault test: chmod read-only not enforced on this host");
            return;
        }

        let error = result.expect_err("must fail: the settings commit fails");
        assert_eq!(error.exit_code(), ExitCode::Failed);
        assert_eq!(
            store.entries(),
            vec!["sk-peer".to_owned()],
            "the peer's committed secret must survive the failed add's rollback, \
             and this lane's own write must not survive it either"
        );
        assert!(
            store
                .operations()
                .iter()
                .all(|op| !op.starts_with("delete:")),
            "the peer-guarded rollback must not delete a reference a peer owns: {:?}",
            store.operations()
        );
    }

    /// A failed `models add` commit over a PRE-EXISTING secret at the
    /// stock-converted reference restores the captured value rather than
    /// deleting it (the Absent arm would delete the pre-existing secret, and
    /// skipping capture would do the same).
    #[cfg(unix)]
    #[test]
    fn add_commit_failure_restores_the_pre_existing_stock_slot_secret() {
        use std::os::unix::fs::PermissionsExt as _;

        let _env_lock = ENV_LOCK.lock().unwrap_or_else(|p| p.into_inner());
        let home = TempHome::new("add-restore-pre-existing-stock");
        let _key = TempEnv::set("MODELS_UNIT_TEST_KEY", "sk-failed-add-key");
        let store = RecordingStore::new();
        let preset = ModelPreset::default();
        UserPrefs::load();
        let _earlier = add_model(
            &store,
            "Earlier",
            "earlier-model",
            "http://127.0.0.1:9/v1",
            None,
        );
        assert_eq!(
            UserPrefs::load().advanced.active_model_id.as_deref(),
            Some("default"),
            "fixture: the synthesized stock row starts active"
        );

        // The stock conversion retains id "default", so capture, write and
        // rollback all address `model:default`.
        let stock_reference = CredentialReference::for_model("default");
        store
            .state
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .insert(
                (
                    stock_reference.service.clone(),
                    stock_reference.account.clone(),
                ),
                "sk-pre-existing".to_owned(),
            );

        std::fs::set_permissions(&*home, std::fs::Permissions::from_mode(0o555))
            .expect("make the data dir read-only");
        let fault_induced = std::fs::write(home.join(".persist-fault-probe"), b"x").is_err();
        let result = add(
            &store,
            AddModel {
                preset,
                name: "Stock conversion".to_owned(),
                model: preset.default_model().to_owned(),
                base_url: preset.default_base_url().to_owned(),
                api_key_env: Some("MODELS_UNIT_TEST_KEY".to_owned()),
                api_key_stdin: false,
                context_window: None,
                max_output: None,
                reasoning_effort: None,
                metadata: ModelMetadata::default(),
                set_active: false,
            },
            OutputMode::Human,
        );
        std::fs::set_permissions(&*home, std::fs::Permissions::from_mode(0o755))
            .expect("restore the data dir");
        if !fault_induced {
            eprintln!("skipping persist-fault test: chmod read-only not enforced on this host");
            return;
        }

        let error = result.expect_err("must fail: the settings commit fails");
        assert_eq!(error.exit_code(), ExitCode::Failed);
        assert!(
            error.message.contains("save settings failed"),
            "the failure must be the prefs commit: {}",
            error.message
        );
        assert_eq!(
            store.entries(),
            vec!["sk-pre-existing".to_owned()],
            "the failed add must restore the pre-existing secret, not delete it or leave its own key: {:?}",
            store.entries()
        );
        let prefix = format!(
            "set:{}/{}=",
            stock_reference.service, stock_reference.account
        );
        let operations = store.operations();
        let own_write_index = operations
            .iter()
            .position(|op| op == &format!("{prefix}sk-failed-add-key"))
            .expect("the failing add wrote its replacement before the commit failed");
        let restore_index = operations
            .iter()
            .position(|op| op == &format!("{prefix}sk-pre-existing"))
            .expect("the rollback wrote the previous secret back");
        assert!(
            own_write_index < restore_index,
            "the restore must follow the failed add's overwrite: {operations:?}"
        );
    }

    /// A degraded settings read is not an authoritative observation, so the
    /// transaction refuses BEFORE the closure runs and the keyring is never
    /// touched — there is nothing to roll back. This is the gate that made a
    /// directory-shaped `settings.json` unusable as a commit-failure
    /// fixture, so it keeps its own coverage instead of standing in for the
    /// rollback pin above.
    #[test]
    fn add_refuses_a_degraded_settings_read_before_any_credential_write() {
        let _env_lock = ENV_LOCK.lock().unwrap_or_else(|p| p.into_inner());
        let home = TempHome::new("add-degraded-read");
        let _key = TempEnv::set("MODELS_UNIT_TEST_KEY", "sk-rollback");
        let store = RecordingStore::new();
        // settings.json as a DIRECTORY: the path exists but holds no
        // parseable file, so the read is degraded.
        std::fs::create_dir_all(home.join("settings.json")).expect("place the degraded read");

        let error = add(
            &store,
            AddModel {
                preset: ModelPreset::Deepseek,
                name: "Roll".to_owned(),
                model: "M".to_owned(),
                base_url: "https://api.deepseek.com".to_owned(),
                api_key_env: Some("MODELS_UNIT_TEST_KEY".to_owned()),
                api_key_stdin: false,
                context_window: None,
                max_output: None,
                reasoning_effort: None,
                metadata: ModelMetadata::default(),
                set_active: false,
            },
            OutputMode::Human,
        )
        .expect_err("must fail: the settings read degraded");
        assert_eq!(error.exit_code(), ExitCode::Failed);
        // Round-51 review: the pin must assert the REFUSAL REASON, not just
        // the exit code — a generic save failure with the same code would
        // otherwise satisfy it.
        assert!(
            error.to_string().contains(
                "settings read degraded: the existing settings file could not be read or parsed"
            ),
            "the refusal must name the degraded read: {error}"
        );
        let operations = store.operations();
        assert!(
            !operations.iter().any(|op| op.starts_with("set:")),
            "the degraded-read abort must precede any credential write: {operations:?}"
        );
        assert!(
            store.entries().is_empty(),
            "no credential may outlive the failed add"
        );
    }

    /// The commit-failure peer guard must read the BACKEND, not this
    /// process's cache: the cache was populated by this very transaction's
    /// `set`, so a plain `get` always answers what this call wrote, the
    /// guard can never fire in production, and the restore silently
    /// clobbers a peer process's committed secret (review follow-up).
    /// Regression pin: with the guard switched back to `get`, the peer's
    /// secret below is overwritten by the stale `sk-old` restore.
    #[test]
    #[cfg(unix)]
    fn commit_failure_restore_leaves_a_peer_committed_secret_alone() {
        use std::os::unix::fs::PermissionsExt as _;

        let _env_lock = ENV_LOCK.lock().unwrap_or_else(|p| p.into_inner());
        let home = TempHome::new("edit-peer-guard");
        let _old = TempEnv::set("MODELS_UNIT_TEST_KEY", "sk-old");
        let store = RecordingStore::new();
        let id = add_model(
            &store,
            "Peer",
            "M",
            "https://api.deepseek.com",
            Some("MODELS_UNIT_TEST_KEY"),
        );
        let _new = TempEnv::set("MODELS_UNIT_TEST_KEY", "sk-new");

        // A concurrent writer commits its own secret for the same reference
        // right after this transaction's write, before the commit fails.
        store.arm_peer_commit_after_set(&CredentialReference::for_model(&id), "sk-peer");

        std::fs::set_permissions(&*home, std::fs::Permissions::from_mode(0o555))
            .expect("make the data dir read-only");
        let result = edit_credential(&store, &id, Some("MODELS_UNIT_TEST_KEY"), false);
        std::fs::set_permissions(&*home, std::fs::Permissions::from_mode(0o755))
            .expect("restore the data dir");

        let error = result.expect_err("must fail: the settings commit fails");
        assert_eq!(error.exit_code(), ExitCode::Failed);
        assert_eq!(
            store.entries(),
            vec!["sk-peer".to_owned()],
            "the peer's committed secret must survive the failed save's restore"
        );
    }

    /// The CLI Absent arm's peer guard (review round-2: the GUI pinned both
    /// arms, the CLI only the Replace shape): a save whose previous secret
    /// is verified-absent rolls back by DELETING its write — and that
    /// delete must be skipped when a peer committed its own secret for the
    /// reference inside the window, or the rollback would erase the peer's
    /// credential.
    #[test]
    // The commit failure is staged by making the data dir read-only, which
    // needs std::os::unix. Without this gate the CLI test target does not
    // compile on Windows (E0433: cannot find `unix` in `os`), and the
    // sibling peer-guard test above is unix-only for the same reason.
    #[cfg(unix)]
    fn commit_failure_absent_arm_leaves_a_peer_committed_secret_alone() {
        use std::os::unix::fs::PermissionsExt as _;

        let _env_lock = ENV_LOCK.lock().unwrap_or_else(|p| p.into_inner());
        let home = TempHome::new("edit-peer-guard-absent");
        let store = RecordingStore::new();
        // The reference starts ABSENT (no stored secret), so the failed
        // save's rollback is the delete arm, not a restore.
        let id = add_model(
            &store,
            "Unconfigured",
            "M",
            "https://api.deepseek.com",
            None,
        );
        let _new = TempEnv::set("MODELS_UNIT_TEST_KEY", "sk-new");

        // A concurrent writer commits its own secret for the same reference
        // right after this transaction's write, before the commit fails.
        store.arm_peer_commit_after_set(&CredentialReference::for_model(&id), "sk-peer");

        std::fs::set_permissions(&*home, std::fs::Permissions::from_mode(0o555))
            .expect("make the data dir read-only");
        let result = edit_credential(&store, &id, Some("MODELS_UNIT_TEST_KEY"), false);
        std::fs::set_permissions(&*home, std::fs::Permissions::from_mode(0o755))
            .expect("restore the data dir");

        let error = result.expect_err("must fail: the settings commit fails");
        assert_eq!(error.exit_code(), ExitCode::Failed);
        assert_eq!(
            store.entries(),
            vec!["sk-peer".to_owned()],
            "the peer's committed secret must survive the failed save's delete"
        );
    }

    /// The CLI add lane's rollback peer guard (review round-4): a failed
    /// add's in-lock rollback deletes the secret it wrote — and that delete
    /// must be skipped when a peer committed its own secret for the same
    /// reference inside the transaction window, or the rollback erases the
    /// peer's credential (the add conversion branch even repoints the
    /// rollback at a retained record's id). The id is generated inside
    /// `add`, so the double arms on ANY set: the peer lands right after
    /// this transaction's own write, the same window the reference-targeted
    /// helper models for edit.
    #[test]
    // The commit failure is staged by making the data dir read-only, which
    // needs std::os::unix; without this gate the CLI test target does not
    // compile on Windows, matching the sibling peer-guard tests above.
    #[cfg(unix)]
    fn add_commit_failure_leaves_a_peer_committed_secret_alone() {
        use std::os::unix::fs::PermissionsExt as _;

        let _env_lock = ENV_LOCK.lock().unwrap_or_else(|p| p.into_inner());
        let home = TempHome::new("add-peer-guard");
        let _key = TempEnv::set("MODELS_UNIT_TEST_KEY", "sk-new");
        let store = RecordingStore::new();
        // A seed record first: it creates settings.json and the lock file
        // the read-only staging below depends on (a fresh home cannot
        // create the lock, and the transaction would fail before the
        // keyring write — the same setup shape the edit-lane peer tests
        // use). Distinct identity, so the add below is not an
        // occupied-identity refusal.
        let _seed = add_model(
            &store,
            "Seed",
            "SeedModel",
            "https://seed.example.com",
            None,
        );
        store.arm_peer_commit_after_any_set("sk-peer");

        std::fs::set_permissions(&*home, std::fs::Permissions::from_mode(0o555))
            .expect("make the data dir read-only");
        let result = add(
            &store,
            AddModel {
                preset: ModelPreset::Deepseek,
                name: "Fresh".to_owned(),
                model: "M".to_owned(),
                base_url: "https://api.deepseek.com".to_owned(),
                api_key_env: Some("MODELS_UNIT_TEST_KEY".to_owned()),
                api_key_stdin: false,
                context_window: None,
                max_output: None,
                reasoning_effort: None,
                metadata: ModelMetadata::default(),
                set_active: false,
            },
            OutputMode::Human,
        );
        std::fs::set_permissions(&*home, std::fs::Permissions::from_mode(0o755))
            .expect("restore the data dir");

        let error = result.expect_err("must fail: the settings commit fails");
        assert_eq!(error.exit_code(), ExitCode::Failed);
        assert_eq!(
            store.entries(),
            vec!["sk-peer".to_owned()],
            "the peer's committed secret must survive the failed add's delete"
        );
    }

    /// A record that DECLARES keyless auth (`auth_mode = "none"`) with a
    /// residual stored credential must survive an ordinary metadata edit
    /// with that credential intact (round-51 review). The edit carries no
    /// credential option and no `--yes` confirmation, so it must not perform
    /// destructive cleanup behind the caller's back — the explicit
    /// `--clear-api-key --yes` lane (and an explicit replacement) own that.
    /// The declaration itself is kept, and the explicit clear still deletes
    /// the tracked entry and reports `credential: cleared`.
    #[test]
    fn edit_of_a_keyless_record_preserves_the_stored_credential_until_explicit_clear() {
        let _env_lock = ENV_LOCK.lock().unwrap_or_else(|p| p.into_inner());
        let _home = TempHome::new("edit-keyless-declaration");
        let store = RecordingStore::new();
        let id = "keyless-model";
        let reference = CredentialReference::for_model(id);
        // The dual state the GUI's intercept exists to prevent: a record
        // that DECLARES keyless auth while a credential is stored under its
        // reference. Only a hand-written settings.json (or another writer)
        // can produce it — `models add` hardcodes `auth_mode: None`.
        store
            .set(&reference, "sk-stored")
            .expect("seed the stored credential");
        UserPrefs::update_transaction(|prefs| {
            prefs.advanced.saved_models.push(SavedModel {
                auth_mode: Some("none".to_owned()),
                id: id.to_owned(),
                name: "Keyless".to_owned(),
                alias: None,
                preset: ModelPreset::OpenaiCompatible,
                context_window_tokens: None,
                max_output_tokens: None,
                reasoning_effort: None,
                model: "keyless-model".to_owned(),
                base_url: "https://gateway.example.test/v1".to_owned(),
                provider_kind: None,
                vendor: None,
                endpoint_mode: None,
                image_capability_override: Default::default(),
                vision_model_id: None,
                api_key: String::new(),
                credential_ref: Some(reference.clone()),
                credential_state: CredentialState::Configured,
                has_secret: true,
                credential_action: None,
                first_run_synthesized: false,
            });
            Ok(())
        })
        .expect("the keyless record is planted");

        // An unrelated field edit, no credential flag: nothing may be
        // deleted, and the receipt must say so.
        let outcome = edit(
            &store,
            EditModel {
                id: id.to_owned(),
                changes: Box::new(ModelEdit {
                    name: Some("Keyless renamed".to_owned()),
                    ..ModelEdit::default()
                }),
                api_key_env: None,
                api_key_stdin: false,
                clear_api_key: false,
                yes: false,
                set_active: false,
            },
            OutputMode::Human,
        )
        .expect("the edit succeeds");

        assert!(
            outcome.stdout.contains("credential: unchanged"),
            "the metadata edit must not claim a credential change: {}",
            outcome.stdout
        );
        assert_eq!(
            store.entries(),
            vec!["sk-stored".to_owned()],
            "the declared-keyless record's stored credential must be preserved: {:?}",
            store.entries()
        );
        let prefs = UserPrefs::load();
        let record = prefs.model_by_id(id).expect("the record survives the edit");
        assert_eq!(
            record.auth_mode.as_deref(),
            Some("none"),
            "the keyless declaration must be kept"
        );
        assert_eq!(
            record.credential_state,
            CredentialState::Configured,
            "the stored credential bookkeeping must be carried over"
        );
        assert_eq!(
            record.credential_ref,
            Some(reference.clone()),
            "the tracked credential reference must be kept"
        );
        assert!(record.has_secret);

        // The explicit clear lane still owns cleanup: it deletes the tracked
        // entry and reports `cleared`.
        let outcome = edit_credential(&store, id, None, true).expect("the clear succeeds");
        assert!(
            outcome.stdout.contains("credential: cleared"),
            "the explicit clear must report the cleared credential: {}",
            outcome.stdout
        );
        assert!(
            store.entries().is_empty(),
            "the explicit clear must delete the tracked credential: {:?}",
            store.entries()
        );
        let prefs = UserPrefs::load();
        let record = prefs
            .model_by_id(id)
            .expect("the record survives the clear");
        assert_eq!(record.auth_mode.as_deref(), Some("none"));
        assert_eq!(record.credential_state, CredentialState::Missing);
        assert!(record.credential_ref.is_none());
    }

    /// Round-51 review (cross-lane): a declared-keyless record carrying a
    /// legacy plaintext residue AND an already-tracked credential reference
    /// must keep that reference through the load-time migration, or a later
    /// explicit clear sees no tracked entry and reports `unchanged` while
    /// the keyring entry survives. The explicit `--clear-api-key --yes`
    /// lane here runs after `UserPrefs::load` migrates the residue and must
    /// still delete the entry and report `cleared`.
    #[test]
    fn explicit_clear_removes_tracked_credential_after_keyless_plaintext_migration() {
        let _env_lock = ENV_LOCK.lock().unwrap_or_else(|p| p.into_inner());
        let home = TempHome::new("edit-keyless-migrate-clear");
        let store = RecordingStore::new();
        let id = "keyless-migrated";
        let reference = CredentialReference::for_model(id);
        store
            .set(&reference, "sk-tracked-migrated")
            .expect("seed the tracked credential");
        UserPrefs::update_transaction(|prefs| {
            prefs.advanced.saved_models.push(SavedModel {
                auth_mode: Some("none".to_owned()),
                id: id.to_owned(),
                name: "Keyless migrated".to_owned(),
                alias: None,
                preset: ModelPreset::OpenaiCompatible,
                context_window_tokens: None,
                max_output_tokens: None,
                reasoning_effort: None,
                model: "keyless-migrated".to_owned(),
                base_url: "https://gateway.example.test/v1".to_owned(),
                provider_kind: None,
                vendor: None,
                endpoint_mode: None,
                image_capability_override: Default::default(),
                vision_model_id: None,
                api_key: String::new(),
                credential_ref: Some(reference.clone()),
                credential_state: CredentialState::Configured,
                has_secret: true,
                credential_action: None,
                first_run_synthesized: false,
            });
            Ok(())
        })
        .expect("the tracked keyless record is planted");

        // `SavedModel::api_key` is skip_serializing; inject the legacy
        // plaintext residue as the on-disk value shape the migration scrubs.
        let settings = home.join("settings.json");
        let raw = std::fs::read_to_string(&settings).expect("read settings");
        let mut document: serde_json::Value = serde_json::from_str(&raw).expect("parse settings");
        let row = document["advanced"]["saved_models"]
            .as_array_mut()
            .expect("saved models array")
            .iter_mut()
            .find(|row| row["id"] == id)
            .expect("planted row");
        row["api_key"] = serde_json::json!("sk-legacy-residue");
        std::fs::write(&settings, serde_json::to_string_pretty(&document).unwrap())
            .expect("write settings with legacy residue");

        // The edit pre-check loads prefs read-only (no migration); the
        // migration runs later inside the clear transaction load, and the
        // clear must still observe the tracked reference via the injected
        // store (the CLI transaction's migration store is the production
        // system store; this test pins the post-migration clear receipt and
        // the prefs-level keyless guard pins live in platform/prefs tests).
        let outcome = edit_credential(&store, id, None, true).expect("the clear succeeds");
        assert!(
            outcome.stdout.contains("credential: cleared"),
            "the explicit clear must report the cleared credential: {}",
            outcome.stdout
        );
        assert!(
            store.entries().is_empty(),
            "the tracked keyring entry must be deleted after migration: {:?}",
            store.entries()
        );
        let prefs = UserPrefs::load();
        let record = prefs
            .model_by_id(id)
            .expect("the record survives the clear");
        assert_eq!(record.auth_mode.as_deref(), Some("none"));
        assert_eq!(record.credential_state, CredentialState::Missing);
        assert!(record.credential_ref.is_none());
    }

    /// A record that declares keyless auth and has NO stored credential
    /// reference across all three edit lanes (round-51 review, strengthening
    /// the round-51 pin that only rejected `set:`/`delete:` ops on an
    /// unreachable-in-practice empty edit):
    ///
    /// - an ordinary metadata edit (a real `--name` change, no credential
    ///   flag — the shape `parse_edit` accepts) must touch the KEYRING NOT
    ///   AT ALL: synthesizing `model:{id}` would fire a spurious delete
    ///   against a reference this lane never wrote (the round-20-M1
    ///   spurious-delete class this fixture family exists to prevent), so
    ///   the op log stays EMPTY and the receipt says `unchanged`;
    /// - the explicit `--clear-api-key --yes` lane on the same shape has
    ///   nothing stored to clear — it must also stay a no-op (`unchanged`,
    ///   zero ops), not invent a reference to delete;
    /// - an explicit key replacement is the caller deliberately
    ///   re-authenticating: the stale declaration yields, the key lands at
    ///   the synthesized deterministic slot, and the record ends
    ///   configured.
    #[test]
    fn edit_of_a_keyless_record_without_a_stored_reference_never_touches_the_keyring() {
        let _env_lock = ENV_LOCK.lock().unwrap_or_else(|p| p.into_inner());
        let _home = TempHome::new("edit-keyless-no-ref");
        let store = RecordingStore::new();
        let id = "keyless-bare-model";
        UserPrefs::update_transaction(|prefs| {
            prefs.advanced.saved_models.push(SavedModel {
                auth_mode: Some("none".to_owned()),
                id: id.to_owned(),
                name: "Keyless bare".to_owned(),
                alias: None,
                preset: ModelPreset::OpenaiCompatible,
                context_window_tokens: None,
                max_output_tokens: None,
                reasoning_effort: None,
                model: "keyless-bare-model".to_owned(),
                base_url: "https://gateway.example.test/v1".to_owned(),
                provider_kind: None,
                vendor: None,
                endpoint_mode: None,
                image_capability_override: Default::default(),
                vision_model_id: None,
                api_key: String::new(),
                credential_ref: None,
                credential_state: CredentialState::Missing,
                has_secret: false,
                credential_action: None,
                first_run_synthesized: false,
            });
            Ok(())
        })
        .expect("the bare keyless record is planted");

        // Leg 1: a REACHABLE metadata edit (a name change, no credential
        // flag) — the store must not be touched AT ALL, and the receipt
        // must say `unchanged`.
        let outcome = edit(
            &store,
            EditModel {
                id: id.to_owned(),
                changes: Box::new(ModelEdit {
                    name: Some("Keyless bare renamed".to_owned()),
                    ..ModelEdit::default()
                }),
                api_key_env: None,
                api_key_stdin: false,
                clear_api_key: false,
                yes: false,
                set_active: false,
            },
            OutputMode::Human,
        )
        .expect("the metadata edit succeeds");
        assert!(
            outcome.stdout.contains("credential: unchanged"),
            "the receipt must report `unchanged` when there was nothing to \
             remove, not a success-shaped `cleared`: {}",
            outcome.stdout
        );
        assert!(
            store.operations().is_empty(),
            "the metadata edit must not touch the keyring at all: {:?}",
            store.operations()
        );

        // Leg 2: the explicit clear on the same declared-keyless, no-ref
        // shape — nothing stored, so it stays a zero-op no-op too.
        let outcome = edit_credential(&store, id, None, true).expect("the clear succeeds");
        assert!(
            outcome.stdout.contains("credential: unchanged"),
            "a clear with no stored reference must report `unchanged`: {}",
            outcome.stdout
        );
        assert!(
            store.operations().is_empty(),
            "the clear must not synthesize a reference to delete: {:?}",
            store.operations()
        );
        let prefs = UserPrefs::load();
        let record = prefs
            .model_by_id(id)
            .expect("the record survives the clear");
        assert_eq!(
            record.auth_mode.as_deref(),
            Some("none"),
            "the keyless declaration must be kept"
        );
        assert_eq!(
            record.credential_state,
            CredentialState::Missing,
            "the record stays missing"
        );

        // Leg 3: an explicit key replacement — the stale declaration yields,
        // the key lands at the synthesized deterministic slot, and the
        // record ends configured.
        let _key = TempEnv::set("MODELS_UNIT_TEST_KEY", "sk-replacement");
        let outcome = edit_credential(&store, id, Some("MODELS_UNIT_TEST_KEY"), false)
            .expect("the replacement succeeds");
        assert!(
            outcome.stdout.contains("credential: replaced"),
            "the replacement must report its receipt: {}",
            outcome.stdout
        );
        assert_eq!(
            store.operations(),
            vec![
                "get_authoritative:pinvou3-model-api-key/model:keyless-bare-model".to_owned(),
                "set:pinvou3-model-api-key/model:keyless-bare-model=sk-replacement".to_owned(),
            ],
            "exactly the replacement's capture and write, at the synthesized slot: {:?}",
            store.operations()
        );
        let prefs = UserPrefs::load();
        let record = prefs
            .model_by_id(id)
            .expect("the record survives the replacement");
        assert_eq!(
            record.auth_mode.as_deref(),
            None,
            "the explicit replacement clears the stale keyless declaration"
        );
        assert_eq!(record.credential_state, CredentialState::Configured);
        assert_eq!(
            record.credential_ref.as_ref().map(|r| r.account.as_str()),
            Some("model:keyless-bare-model"),
            "the synthesized reference is tracked"
        );
    }

    fn model_with_pointer(id: &str, reference: CredentialReference) -> SavedModel {
        SavedModel {
            auth_mode: None,
            id: id.to_owned(),
            name: format!("Model {id}"),
            alias: None,
            preset: ModelPreset::OpenaiCompatible,
            context_window_tokens: None,
            max_output_tokens: None,
            reasoning_effort: None,
            model: format!("wire-{id}"),
            base_url: format!("https://{id}.example.test/v1"),
            provider_kind: None,
            vendor: None,
            endpoint_mode: None,
            image_capability_override: Default::default(),
            vision_model_id: None,
            api_key: String::new(),
            credential_ref: Some(reference),
            credential_state: CredentialState::Configured,
            has_secret: true,
            credential_action: None,
            first_run_synthesized: false,
        }
    }

    fn foreign_model_slot_reference() -> CredentialReference {
        CredentialReference {
            service: "pinvou3-search-api-key".to_owned(),
            account: "search:tavily".to_owned(),
            version: 1,
        }
    }

    fn seed_backend_secret(store: &RecordingStore, reference: &CredentialReference, secret: &str) {
        store
            .state
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .insert(
                (reference.service.clone(), reference.account.clone()),
                secret.to_owned(),
            );
    }

    fn backend_secret(store: &RecordingStore, reference: &CredentialReference) -> Option<String> {
        store
            .state
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .get(&(reference.service.clone(), reference.account.clone()))
            .cloned()
    }

    /// A foreign-service `credential_ref` on a model is dropped from settings
    /// by `--clear-api-key --yes` (reporting `cleared`), while the foreign
    /// keyring slot is neither read nor deleted.
    #[test]
    fn edit_clear_with_a_foreign_credential_pointer_removes_pointer_not_secret() {
        let _env_lock = ENV_LOCK.lock().unwrap_or_else(|p| p.into_inner());
        let _home = TempHome::new("edit-clear-foreign-pointer");
        let _env = TempEnv::unset(MODEL_API_KEY_ENV_OVERRIDE);
        let store = RecordingStore::new();
        let foreign = foreign_model_slot_reference();
        seed_backend_secret(&store, &foreign, "sk-foreign-tavily");
        let id = "foreign-pointer-model";
        UserPrefs::update_transaction(|prefs| {
            prefs
                .advanced
                .saved_models
                .push(model_with_pointer(id, foreign.clone()));
            Ok(())
        })
        .expect("plant the foreign-pointer model");

        let ops_before = store.operations().len();
        let outcome = edit(
            &store,
            EditModel {
                id: id.to_owned(),
                changes: Box::new(ModelEdit::default()),
                api_key_env: None,
                api_key_stdin: false,
                clear_api_key: true,
                yes: true,
                set_active: false,
            },
            OutputMode::Json,
        )
        .expect("clear succeeds");
        let json: serde_json::Value =
            serde_json::from_str(&outcome.stdout).expect("JSON receipt parses");

        assert_eq!(
            json["credential"],
            serde_json::json!("cleared"),
            "a stored pointer removed from settings reports cleared: {json}"
        );
        let record = UserPrefs::load()
            .model_by_id(id)
            .expect("the model row survives clear")
            .clone();
        assert_eq!(record.credential_ref, None);
        assert_eq!(record.credential_state, CredentialState::Missing);
        assert_eq!(
            backend_secret(&store, &foreign).as_deref(),
            Some("sk-foreign-tavily"),
            "the foreign keyring slot must never be deleted"
        );
        let operations = store.operations();
        assert!(
            operations[ops_before..].is_empty(),
            "clear must not issue any keyring op for a foreign pointer: {:?}",
            &operations[ops_before..]
        );
    }

    /// `models remove` on a foreign-pointer row drops the row and leaves the
    /// foreign slot untouched.
    #[test]
    fn remove_with_a_foreign_credential_pointer_leaves_the_foreign_secret() {
        let _env_lock = ENV_LOCK.lock().unwrap_or_else(|p| p.into_inner());
        let _home = TempHome::new("remove-foreign-pointer");
        let _env = TempEnv::unset(MODEL_API_KEY_ENV_OVERRIDE);
        let store = RecordingStore::new();
        let _other = add_model(
            &store,
            "Other",
            "other-model",
            "https://other.example.test/v1",
            None,
        );
        let foreign = foreign_model_slot_reference();
        seed_backend_secret(&store, &foreign, "sk-foreign-tavily");
        let id = "foreign-remove-model";
        UserPrefs::update_transaction(|prefs| {
            prefs
                .advanced
                .saved_models
                .push(model_with_pointer(id, foreign.clone()));
            Ok(())
        })
        .expect("plant the foreign-pointer model");

        let ops_before = store.operations().len();
        let outcome = remove(&store, id, true, OutputMode::Json).expect("remove succeeds");
        let json: serde_json::Value =
            serde_json::from_str(&outcome.stdout).expect("JSON receipt parses");

        assert_eq!(json["removed"], serde_json::json!(id));
        assert!(
            UserPrefs::load().model_by_id(id).is_none(),
            "the model row must be removed"
        );
        assert_eq!(
            backend_secret(&store, &foreign).as_deref(),
            Some("sk-foreign-tavily"),
            "remove must not delete the foreign keyring slot"
        );
        let operations = store.operations();
        assert!(
            operations[ops_before..].is_empty(),
            "remove must not issue any keyring op for a foreign pointer: {:?}",
            &operations[ops_before..]
        );
    }

    /// Honest key resolution and `show --reveal-key` never follow a
    /// foreign-service pointer (or emit its secret).
    #[test]
    fn foreign_credential_pointer_is_not_read_by_resolve_or_reveal() {
        let _env_lock = ENV_LOCK.lock().unwrap_or_else(|p| p.into_inner());
        let _home = TempHome::new("resolve-foreign-pointer");
        let _env = TempEnv::unset(MODEL_API_KEY_ENV_OVERRIDE);
        let store = RecordingStore::new();
        let foreign = foreign_model_slot_reference();
        seed_backend_secret(&store, &foreign, "sk-foreign-tavily");
        let id = "foreign-reveal-model";
        UserPrefs::update_transaction(|prefs| {
            prefs
                .advanced
                .saved_models
                .push(model_with_pointer(id, foreign.clone()));
            Ok(())
        })
        .expect("plant the foreign-pointer model");

        let model = UserPrefs::load_for_validation()
            .and_then(|prefs| prefs.model_by_id(id).cloned())
            .expect("planted model loads");
        let ops_before = store.operations().len();
        assert_eq!(
            resolve_saved_model_key_honest(&store, &model),
            Ok(None),
            "a foreign pointer resolves as no model secret"
        );
        assert!(
            store.operations()[ops_before..].is_empty(),
            "foreign resolution must not touch the store at all: {:?}",
            &store.operations()[ops_before..]
        );

        let shown = show(&store, id, true, OutputMode::Json).expect("show succeeds");
        let json: serde_json::Value =
            serde_json::from_str(&shown.stdout).expect("JSON reveal parses");
        assert_eq!(json["api_key"], serde_json::Value::Null);
        assert_eq!(json["api_key_source"], serde_json::json!("none"));
        assert!(!shown.stdout.contains("sk-foreign-tavily"));
        let operations = store.operations();
        assert!(
            operations[ops_before..]
                .iter()
                .all(|op| !op.contains(&foreign.account)),
            "reveal must not read the foreign slot: {:?}",
            &operations[ops_before..]
        );
    }

    /// Positive control for the namespace gate: a NONCANONICAL account inside
    /// the model service namespace IS followed by resolve and clear, so the
    /// foreign-pointer pins above cannot pass on broken plumbing.
    #[test]
    fn noncanonical_same_service_model_pointer_is_followed_and_cleared() {
        let _env_lock = ENV_LOCK.lock().unwrap_or_else(|p| p.into_inner());
        let _home = TempHome::new("resolve-custom-model-pointer");
        let _env = TempEnv::unset(MODEL_API_KEY_ENV_OVERRIDE);
        let store = RecordingStore::new();
        let custom = CredentialReference {
            service: CredentialReference::for_model("custom-model").service,
            account: "custom-model-slot".to_owned(),
            version: 1,
        };
        seed_backend_secret(&store, &custom, "sk-custom-slot");
        let id = "custom-model";
        UserPrefs::update_transaction(|prefs| {
            prefs
                .advanced
                .saved_models
                .push(model_with_pointer(id, custom.clone()));
            Ok(())
        })
        .expect("plant the noncanonical model pointer");

        let model = UserPrefs::load_for_validation()
            .and_then(|prefs| prefs.model_by_id(id).cloned())
            .expect("planted model loads");
        assert_eq!(
            resolve_saved_model_key_honest(&store, &model)
                .unwrap()
                .as_deref(),
            Some("sk-custom-slot"),
            "same-service noncanonical pointers must resolve their stored secret"
        );

        let outcome = edit_credential(&store, id, None, true).expect("clear succeeds");
        assert!(
            outcome.stdout.contains("credential: cleared"),
            "clear must report cleared: {}",
            outcome.stdout
        );
        assert_eq!(
            backend_secret(&store, &custom),
            None,
            "clear must delete the tracked noncanonical model slot"
        );
    }

    /// `settings search set --clear --yes` also reports `credential: cleared`
    /// when it drops a foreign-service pointer from settings while leaving
    /// the foreign slot intact.
    #[test]
    fn search_clear_with_a_foreign_credential_pointer_reports_cleared_without_deleting() {
        let _env_lock = ENV_LOCK.lock().unwrap_or_else(|p| p.into_inner());
        let _home = TempHome::new("search-clear-foreign-pointer");
        let store = RecordingStore::new();
        let foreign_model_ref = CredentialReference::for_model("some-model");
        seed_backend_secret(&store, &foreign_model_ref, "sk-foreign-model-secret");
        UserPrefs::update_transaction(|prefs| {
            let credential = prefs
                .search
                .credentials
                .entry(SearchProvider::Metaso)
                .or_default();
            credential.credential_ref = Some(foreign_model_ref.clone());
            credential.credential_state = CredentialState::Configured;
            credential.has_secret = true;
            Ok(())
        })
        .expect("plant the foreign-pointer search credential");

        let ops_before = store.operations().len();
        let outcome = search_set(
            &store,
            SearchProvider::Metaso,
            &None,
            true,
            true,
            OutputMode::Json,
        )
        .expect("search clear succeeds");
        let json: serde_json::Value =
            serde_json::from_str(&outcome.stdout).expect("JSON receipt parses");

        assert_eq!(json["credential"], serde_json::json!("cleared"));
        let saved = UserPrefs::load();
        assert!(
            saved
                .search
                .credentials
                .get(&SearchProvider::Metaso)
                .is_none_or(|credential| {
                    credential.credential_ref.is_none()
                        && credential.credential_state == CredentialState::Missing
                }),
            "cleared foreign pointer must not remain tracked on the provider"
        );
        assert_eq!(
            backend_secret(&store, &foreign_model_ref).as_deref(),
            Some("sk-foreign-model-secret"),
            "the foreign model slot must not be deleted"
        );
        let operations = store.operations();
        assert!(
            operations[ops_before..].is_empty(),
            "search clear must not issue any keyring op for a foreign pointer: {:?}",
            &operations[ops_before..]
        );
    }

    /// A keyless `add` onto an occupied identity must be a REFUSAL, not an
    /// exit-0 no-op: the old shape persisted nothing and silently discarded
    /// `--name` and every limit (review follow-up).
    #[test]
    fn keyless_add_to_an_occupied_identity_is_refused() {
        let _env_lock = ENV_LOCK.lock().unwrap_or_else(|p| p.into_inner());
        let _home = TempHome::new("add-keyless-occupied");
        let store = RecordingStore::new();
        let id = add_model(&store, "First", "M", "https://api.deepseek.com", None);

        let error = add(
            &store,
            AddModel {
                preset: ModelPreset::Deepseek,
                name: "Second".to_owned(),
                model: "M".to_owned(),
                base_url: "https://api.deepseek.com".to_owned(),
                api_key_env: None,
                api_key_stdin: false,
                context_window: Some(4096),
                max_output: None,
                reasoning_effort: None,
                metadata: ModelMetadata::default(),
                set_active: false,
            },
            OutputMode::Human,
        )
        .expect_err("a keyless add onto an occupied identity must be refused");

        assert_eq!(error.exit_code(), ExitCode::Failed);
        assert!(
            // Round-7 review: the embedded id itself, not just the prefix.
            error
                .to_string()
                .contains(&format!("already exists (id {id})")),
            "the refusal must name the occupied identity: {error}"
        );
        let prefs = UserPrefs::load();
        let kept = prefs
            .model_by_id(&id)
            .expect("the occupying record survives");
        assert_eq!(kept.name, "First", "the record must stay untouched");
        assert!(
            store.operations().iter().all(|op| !op.starts_with("set:")),
            "the refusal must precede any credential effect: {:?}",
            store.operations()
        );
    }

    /// Corrupt settings must not be consumed by the edit pre-validation:
    /// `models edit` must report the documented degraded refusal (exit 1)
    /// BEFORE any secret resolution — a missing `--api-key-env` variable on
    /// a corrupt store must surface the degraded diagnosis, not the env
    /// error, and `--api-key-stdin` must never be read for a command that is
    /// already doomed (round-11). The pre-validation probe is read-only, so
    /// the refusal must also leave the corrupt file byte-identical in place
    /// (no quarantine, no defaults-derived rewrite; quarantine stays owned
    /// by the transaction lanes, as the pre-check-consumes-quarantine rule
    /// requires).
    #[test]
    fn corrupt_settings_edit_refuses_degraded_before_secret_resolution() {
        let _env_lock = ENV_LOCK.lock().unwrap_or_else(|p| p.into_inner());
        let home = TempHome::new("edit-corrupt-precheck");
        let settings = home.join("settings.json");
        let store = RecordingStore::new();
        let edit_named = |id: &str, api_key_env: Option<&str>| {
            edit(
                &store,
                EditModel {
                    id: id.to_owned(),
                    changes: Box::new(ModelEdit {
                        name: Some("Edited".to_owned()),
                        ..ModelEdit::default()
                    }),
                    api_key_env: api_key_env.map(str::to_owned),
                    api_key_stdin: false,
                    clear_api_key: false,
                    yes: false,
                    set_active: false,
                },
                OutputMode::Human,
            )
        };

        std::fs::write(&settings, "{ bad").unwrap();
        let error = edit_named("default", None).expect_err(
            "a corrupt settings.json must refuse `models edit default` first (not write defaults)",
        );
        assert_eq!(error.exit_code(), ExitCode::Failed, "{error}");
        assert!(
            error.to_string().contains("settings read degraded"),
            "the refusal must be the documented degraded error: {error}"
        );
        // The probe is read-only: the corrupt file stays byte-identical in
        // place, and no quarantine copy appears beside it.
        assert_eq!(
            std::fs::read(&settings).unwrap(),
            b"{ bad",
            "the read-only precheck must not touch the corrupt file"
        );
        let quarantined: Vec<_> = std::fs::read_dir(&*home)
            .unwrap()
            .filter_map(|entry| entry.ok())
            .map(|entry| entry.path())
            .filter(|path| {
                path.file_name()
                    .and_then(|name| name.to_str())
                    .is_some_and(|name| name.starts_with("settings.json.corrupt-"))
            })
            .collect();
        assert!(
            quarantined.is_empty(),
            "no quarantine copy: {quarantined:?}"
        );
        assert!(
            store.operations().iter().all(|op| !op.starts_with("set:")),
            "the degraded refusal must precede any keyring effect: {:?}",
            store.operations()
        );

        // A non-default id on a corrupt store is likewise refused degraded
        // (not "model not found").
        let error = edit_named("missing-id", None).expect_err("corrupt store refusal");
        assert_eq!(error.exit_code(), ExitCode::Failed, "{error}");
        assert!(
            error.to_string().contains("settings read degraded"),
            "non-default id must still surface the degraded refusal: {error}"
        );

        // Round-11 ordering pin: with a secret lane armed, the degraded
        // refusal must win over the missing-variable error — the user fixes
        // settings.json, not an env var that was never the problem.
        let error = edit_named("default", Some("PINVOU3_TEST_MISSING_EDIT_KEY"))
            .expect_err("corrupt store must refuse before secret resolution");
        assert!(
            error.to_string().contains("settings read degraded"),
            "the degraded refusal must precede secret resolution (no env-var diagnosis): {error}"
        );
        assert!(
            !error.to_string().contains("PINVOU3_TEST_MISSING_EDIT_KEY"),
            "the missing-env error must not replace the degraded diagnosis: {error}"
        );

        // Recovery: after the file is fixed manually, the same edit applies.
        std::fs::write(
            &settings,
            "{\"theme\":\"liquid-light\",\"language\":\"en\"}",
        )
        .unwrap();
        let outcome = edit_named("default", None).expect("retry succeeds after the fix");
        assert_eq!(outcome.exit_code, ExitCode::Success);
        let prefs = UserPrefs::load();
        assert_eq!(
            prefs
                .model_by_id("default")
                .map(|model| model.name.as_str()),
            Some("Edited")
        );
    }

    /// A BOM-led valid settings file is valid input (Windows editors write
    /// it); it must be parsed, not quarantined and reset to defaults.
    #[test]
    fn bom_settings_edit_preserves_stored_values() {
        let _env_lock = ENV_LOCK.lock().unwrap_or_else(|p| p.into_inner());
        let home = TempHome::new("edit-bom-settings");
        let settings = home.join("settings.json");
        let store = RecordingStore::new();
        std::fs::write(
            &settings,
            "\u{feff}{\"theme\":\"liquid-light\",\"language\":\"en\"}",
        )
        .unwrap();
        let outcome = edit(
            &store,
            EditModel {
                id: "default".to_owned(),
                changes: Box::new(ModelEdit {
                    name: Some("Edited".to_owned()),
                    ..ModelEdit::default()
                }),
                api_key_env: None,
                api_key_stdin: false,
                clear_api_key: false,
                yes: false,
                set_active: false,
            },
            OutputMode::Human,
        )
        .expect("BOM-led valid settings must be editable, not reset");
        assert_eq!(outcome.exit_code, ExitCode::Success);
        let parsed: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&settings).unwrap()).unwrap();
        assert_eq!(parsed["theme"], "liquid-light");
        assert_eq!(parsed["language"], "en");
        let quarantined = std::fs::read_dir(&*home)
            .unwrap()
            .filter_map(|entry| entry.ok())
            .any(|entry| {
                entry
                    .file_name()
                    .to_string_lossy()
                    .starts_with("settings.json.corrupt-")
            });
        assert!(!quarantined, "a valid BOM-led file must not be quarantined");
    }

    /// `models remove` must report the degraded refusal (exit 1) rather than
    /// its min-1 usage error when settings is corrupt.
    #[test]
    fn corrupt_settings_remove_defers_to_transaction_refusal() {
        let _env_lock = ENV_LOCK.lock().unwrap_or_else(|p| p.into_inner());
        let home = TempHome::new("remove-corrupt-precheck");
        let settings = home.join("settings.json");
        let store = RecordingStore::new();
        std::fs::write(&settings, "{ bad").unwrap();
        let error = remove(&store, "default", true, OutputMode::Human)
            .expect_err("corrupt settings must refuse remove first");
        assert_eq!(error.exit_code(), ExitCode::Failed, "{error}");
        assert!(
            error.to_string().contains("settings read degraded"),
            "the refusal must be degraded, not the min-1 usage error: {error}"
        );
        assert!(!settings.exists());
    }

    /// A transaction that aborts before the search-set mutate closure ran
    /// (degraded settings) must not invoke the rollback guard: no keyring
    /// read, no false "keyring may still hold the failed save's secret".
    #[test]
    fn corrupt_settings_search_set_skips_rollback_guard() {
        let _env_lock = ENV_LOCK.lock().unwrap_or_else(|p| p.into_inner());
        let home = TempHome::new("search-set-corrupt-rollback-skip");
        let settings = home.join("settings.json");
        std::fs::write(&settings, "{ bad").unwrap();
        let _key = TempEnv::set("METASO_API_KEY", "sk-new");
        let store = RecordingStore::failing_gets();
        let error = search_set_key(&store, Some("METASO_API_KEY"), false)
            .expect_err("corrupt settings must abort the search-set transaction");
        assert_eq!(error.exit_code(), ExitCode::Failed, "{error}");
        assert!(
            error.to_string().contains("settings read degraded"),
            "the degraded refusal must be reported: {error}"
        );
        assert!(
            !error
                .to_string()
                .contains("verifying the failed save's credential"),
            "nothing was written, so the rollback guard must not run: {error}"
        );
        assert!(
            store
                .operations()
                .iter()
                .all(|op| !op.starts_with("get_authoritative") && !op.starts_with("set:")),
            "no keyring read/write may run when the closure never ran: {:?}",
            store.operations()
        );
    }

    #[test]
    fn corrupt_settings_add_and_search_set_refuse_before_secret_resolution() {
        let _env_lock = ENV_LOCK.lock().unwrap_or_else(|p| p.into_inner());
        let home = TempHome::new("pre-secret-degraded-gate");
        let settings = home.join("settings.json");
        let _missing = TempEnv::unset("CLI_PRESECRET_MISSING_KEY");
        let store = RecordingStore::new();

        std::fs::write(&settings, "{ bad").unwrap();
        let error = add(
            &store,
            AddModel {
                preset: ModelPreset::Deepseek,
                name: "Degraded".to_owned(),
                model: "deepseek-v4-pro".to_owned(),
                base_url: ModelPreset::Deepseek.default_base_url().to_owned(),
                api_key_env: Some("CLI_PRESECRET_MISSING_KEY".to_owned()),
                api_key_stdin: false,
                context_window: None,
                max_output: None,
                reasoning_effort: None,
                metadata: ModelMetadata::default(),
                set_active: false,
            },
            OutputMode::Human,
        )
        .expect_err("corrupt settings must refuse add before the missing-env diagnosis");
        assert!(
            error.to_string().contains("settings read degraded"),
            "degraded diagnosis wins over the env error: {error}"
        );
        assert!(
            !error.to_string().contains("is not set"),
            "the missing env var must not mask the degraded store: {error}"
        );
        assert!(
            store.operations().is_empty(),
            "no keyring effect may run before the degraded refusal: {:?}",
            store.operations()
        );
        assert!(
            !settings.exists(),
            "the add self-heal lane must have quarantined the syntax-corrupt file"
        );
        assert!(
            std::fs::read_dir(&*home)
                .unwrap()
                .filter_map(|entry| entry.ok())
                .any(|entry| entry
                    .file_name()
                    .to_string_lossy()
                    .starts_with("settings.json.corrupt-")),
            "the quarantine evidence must be preserved"
        );

        std::fs::write(&settings, "{ bad").unwrap();
        let error = search_set_key(&store, Some("CLI_PRESECRET_MISSING_KEY"), false)
            .expect_err("corrupt settings must refuse search set before secret resolution");
        assert!(
            error.to_string().contains("settings read degraded"),
            "degraded diagnosis wins over the env error: {error}"
        );
        assert!(
            !error.to_string().contains("is not set"),
            "the missing env var must not mask the degraded store: {error}"
        );
        assert!(
            store.operations().is_empty(),
            "no keyring effect may run before the degraded refusal: {:?}",
            store.operations()
        );
    }

    /// Round-11 finding 2: `resolve_search_key` is a read-only probe lane,
    /// so it must use the non-persisting validation load — a corrupt
    /// settings.json must refuse with the degraded diagnosis (surfaced as a
    /// `credential_unavailable` row by the search-test caller) instead of
    /// quarantining the file (the probe would consume the quarantine and
    /// let the next save commit defaults over the user's config).
    #[test]
    fn resolve_search_key_refuses_a_degraded_store_without_quarantining() {
        let _env_lock = ENV_LOCK.lock().unwrap_or_else(|p| p.into_inner());
        let home = TempHome::new("search-key-degraded-refusal");
        let settings = home.join("settings.json");
        std::fs::write(&settings, "{ bad").unwrap();
        let store = RecordingStore::new();

        let error = resolve_search_key(&store, SearchProvider::Metaso)
            .expect_err("a corrupt settings.json must refuse the read-only search-key probe");
        assert!(
            error.contains("settings read degraded"),
            "the refusal must be the degraded diagnosis, not a false no_api_key: {error}"
        );
        assert_eq!(
            std::fs::read(&settings).unwrap(),
            b"{ bad",
            "the read-only probe must not touch the corrupt file"
        );
        assert!(
            !std::fs::read_dir(&*home)
                .unwrap()
                .filter_map(|entry| entry.ok())
                .any(|entry| entry
                    .file_name()
                    .to_string_lossy()
                    .starts_with("settings.json.corrupt-")),
            "no quarantine copy may appear next to the corrupt file"
        );
        assert!(
            store.operations().iter().all(|op| !op.starts_with("get")),
            "the degraded refusal must precede any keyring read: {:?}",
            store.operations()
        );

        // A valid store still resolves the saved key (guard against
        // over-refusing): a stored Metaso credential resolves through the
        // same lane. The seed rides `MODELS_UNIT_TEST_KEY` (not the Metaso
        // env name) so the env tier cannot shadow the store tier; the
        // corrupt file is replaced first or the transaction would refuse.
        std::fs::write(
            &settings,
            "{\"theme\":\"liquid-light\",\"language\":\"en\"}",
        )
        .unwrap();
        let _seed_key = TempEnv::set("MODELS_UNIT_TEST_KEY", "sk-seeded");
        search_set_key(&store, Some("MODELS_UNIT_TEST_KEY"), false)
            .expect("the seeding search set must succeed");
        let key = resolve_search_key(&store, SearchProvider::Metaso)
            .expect("a valid store resolves the saved search key");
        assert_eq!(
            match key {
                ResolvedSearchKey::Key(key) => Some(key),
                other => panic!("expected a resolved key, got {other:?}"),
            }
            .as_deref(),
            Some("sk-seeded")
        );
    }

    /// Round-16 review P2-2: a VALID unmigrated legacy configuration (the
    /// file stores a non-empty plaintext `search.api_key` for the active
    /// provider, nothing under `credentials`) must not collapse into the
    /// plain `no_api_key` verdict — the persisting paths migrate that key
    /// into the credential store, this read-only probe cannot, and retrying
    /// can never change that. The resolver reports the legacy state instead
    /// (the caller renders `legacy_key_unmigrated`), WITHOUT disclosing the
    /// key itself and without any store write, quarantine, or migration.
    #[test]
    fn resolve_search_key_reports_a_valid_legacy_config_as_unmigrated_not_absent() {
        let _env_lock = ENV_LOCK.lock().unwrap_or_else(|p| p.into_inner());
        // Ambient provider configuration must not leak into the resolver's
        // verdict: `resolve_search_key` short-circuits on the provider's
        // `env_key_names` (METASO_API_KEY / BAIDU_SEARCH_API_KEY), so a
        // developer shell exporting a real search key would turn the
        // Metaso arm below into a false `Key(ambient)` instead of the
        // honest `Absent` this contract pins.
        let _isolated_metaso = TempEnv::unset("METASO_API_KEY");
        let _isolated_baidu = TempEnv::unset("BAIDU_SEARCH_API_KEY");
        let home = TempHome::new("search-key-legacy-unmigrated");
        let settings = home.join("settings.json");
        std::fs::write(
            &settings,
            r#"{"search":{"provider":"tavily","api_key":"tvly-legacy-key"}}"#,
        )
        .unwrap();
        let store = RecordingStore::new();

        // The legacy shape for the ACTIVE provider: unmigrated, not absent.
        let resolved = resolve_search_key(&store, SearchProvider::Tavily)
            .expect("a valid legacy file is a resolution, not an error");
        assert!(
            matches!(resolved, ResolvedSearchKey::LegacyUnmigrated),
            "the legacy config must surface as the migration result: {resolved:?}"
        );

        // The read-only contract holds end to end: the file keeps its legacy
        // field verbatim, no quarantine copy appears, and no keyring
        // operation ran (the flag is an observation, never a store lookup).
        assert_eq!(
            std::fs::read(&settings).unwrap(),
            br#"{"search":{"provider":"tavily","api_key":"tvly-legacy-key"}}"#,
            "the read-only probe must not touch or migrate the legacy file"
        );
        assert!(
            !std::fs::read_dir(&*home)
                .unwrap()
                .filter_map(|entry| entry.ok())
                .any(|entry| entry
                    .file_name()
                    .to_string_lossy()
                    .starts_with("settings.json.corrupt-")),
            "no quarantine copy may appear next to the valid file"
        );
        assert!(
            store.operations().is_empty(),
            "the legacy verdict must precede any keyring effect: {:?}",
            store.operations()
        );

        // The promotion targets the ACTIVE provider only: the same legacy
        // key probed against a DIFFERENT provider is honestly absent.
        let resolved = resolve_search_key(&store, SearchProvider::Metaso)
            .expect("a different provider is still a resolution");
        assert!(
            matches!(resolved, ResolvedSearchKey::Absent),
            "the legacy key belongs to the active provider; metaso is honestly absent: {resolved:?}"
        );

        // An already-migrated file (reference stored, legacy field gone) is
        // unaffected: the resolver falls back to the stored-reference path.
        // The migrated shape is written by the REAL `search set` lane so the
        // fixture cannot drift from the product's reference spelling.
        std::fs::write(
            &settings,
            r#"{"theme":"liquid-light","language":"en","search":{"provider":"tavily"}}"#,
        )
        .unwrap();
        let _seed_key = TempEnv::set("MODELS_UNIT_TEST_KEY", "tvly-stored-key");
        search_set(
            &store,
            SearchProvider::Tavily,
            &Some("MODELS_UNIT_TEST_KEY".to_owned()),
            false,
            false,
            OutputMode::Human,
        )
        .expect("the seeding search set must succeed");
        let resolved = resolve_search_key(&store, SearchProvider::Tavily)
            .expect("a migrated store resolves the reference");
        assert!(
            matches!(&resolved, ResolvedSearchKey::Key(key) if key == "tvly-stored-key"),
            "the migrated shape must resolve through the stored reference: {resolved:?}"
        );
    }

    /// The armed peer write must land in the SHARED backend only — the same
    /// contract the GUI double pins
    /// (`armed_peer_write_stays_out_of_the_process_cache`). If the CLI
    /// double's `set` ever leaked the armed value into the process cache,
    /// all three peer-guard pins would silently stop discriminating a plain
    /// `get` from `get_authoritative` while staying green. Runs on every
    /// target (no unix staging involved).
    #[test]
    fn armed_peer_write_stays_out_of_the_process_cache() {
        let store = RecordingStore::new();
        let reference = CredentialReference::for_model("m-r");
        store.arm_peer_commit_after_set(&reference, "sk-peer");
        store.set(&reference, "sk-new").expect("own write lands");
        // Before any authoritative read could refresh the cache: the shared
        // backend already holds the peer's value, while this process's cache
        // must still answer its own write.
        let key = (reference.service.clone(), reference.account.clone());
        assert_eq!(
            store
                .cache
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .get(&key)
                .cloned()
                .flatten(),
            Some("sk-new".to_owned()),
            "the armed peer commit must not touch the process cache"
        );
        assert_eq!(
            store.get_authoritative(&reference).expect("backend read"),
            Some("sk-peer".to_owned()),
            "the backend must hold the peer's committed value"
        );
    }

    /// Round-8 review P3: the same cache-boundary contract for the ADD lane's
    /// arming path (`arm_peer_commit_after_any_set`) — the reference-targeted
    /// witness above covers only `arm_peer_commit_after_set`, so a double
    /// regression that leaked the any-set armed value into the process cache
    /// would have vacated `add_commit_failure_leaves_a_peer_committed_
    /// secret_alone` while that witness stayed green. Same assertion shape,
    /// any-set arming, a generated-reference set. unix-gated like the arming
    /// helper it exercises.
    #[cfg(unix)]
    #[test]
    fn armed_peer_any_set_write_stays_out_of_the_process_cache() {
        let store = RecordingStore::new();
        let reference = CredentialReference::for_model("m-any");
        store.arm_peer_commit_after_any_set("sk-peer-any");
        store.set(&reference, "sk-new").expect("own write lands");
        let key = (reference.service.clone(), reference.account.clone());
        assert_eq!(
            store
                .cache
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .get(&key)
                .cloned()
                .flatten(),
            Some("sk-new".to_owned()),
            "the any-set armed peer commit must not touch the process cache"
        );
        assert_eq!(
            store.get_authoritative(&reference).expect("backend read"),
            Some("sk-peer-any".to_owned()),
            "the backend must hold the any-set armed peer's committed value"
        );
    }

    /// A `store.set` that fails mid-rotation must fail the command (exit 1)
    /// without rolling prefs back to a state that no longer matches the
    /// keyring, and without the rollback being able to write either — the
    /// failure stays honest instead of half-applied.
    #[test]
    fn edit_rotation_store_failure_fails_the_save_cleanly() {
        let _env_lock = ENV_LOCK.lock().unwrap_or_else(|p| p.into_inner());
        let _home = TempHome::new("edit-store-failure");
        let _old = TempEnv::set("MODELS_UNIT_TEST_KEY", "sk-old");
        let store = RecordingStore::new();
        let id = add_model(
            &store,
            "Fragile",
            "M",
            "https://api.deepseek.com",
            Some("MODELS_UNIT_TEST_KEY"),
        );
        let _new = TempEnv::set("MODELS_UNIT_TEST_KEY", "sk-new");

        // The rotation's store write fails: the failure surfaces as a save
        // error, the prefs record is untouched, and the old secret survives.
        let failing = RecordingStore::failing_sets();
        let reference = CredentialReference::for_model(&id);
        failing
            .state
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .insert(
                (reference.service.clone(), reference.account.clone()),
                "sk-old".to_owned(),
            );
        let error = edit_credential(&failing, &id, Some("MODELS_UNIT_TEST_KEY"), false)
            .expect_err("must fail: the keyring write fails");
        assert_eq!(error.exit_code(), ExitCode::Failed);
        assert!(
            error.to_string().contains("credential store unavailable"),
            "the rotation failure is reported as a keyring failure: {error}"
        );
        // The old secret is intact in the store that actually ran, and the
        // failed rotation performed no successful overwrite/delete.
        assert_eq!(failing.entries(), vec!["sk-old".to_owned()]);
        let operations = failing.operations();
        assert!(
            operations
                .iter()
                .any(|op| op.starts_with("get_authoritative:")),
            "the failed rotation must capture the previous value authoritatively: {operations:?}"
        );
        assert!(
            operations
                .iter()
                .all(|op| !op.starts_with("set:") && !op.starts_with("delete:")),
            "the failed store write must not record a successful set/delete: {operations:?}"
        );
        assert_eq!(
            UserPrefs::load()
                .model_by_id(&id)
                .expect("model kept")
                .credential_state,
            CredentialState::Configured
        );
    }

    /// The rotate-on-edit rollback: `--api-key-env` writes over the reference
    /// that held the OLD secret, so a failed save must RESTORE the previous
    /// value — deleting would destroy a secret prefs still references. The
    /// rotation happens inside the closure and succeeds; the failure that
    /// leaves the overwrite stranded is the COMMIT (`save_unlocked`), forced
    /// here by making the product data dir non-writable: the closure still
    /// reads settings.json fine, while the commit's `create_new` tmp write
    /// fails. Unix-only (chmod), the same pattern as the code family's
    /// undiffable-file test; the Windows-reachable variant of commit failure
    /// is pinned by `add_rollback_deletes_the_orphaned_secret` (a read-only
    /// settings.json target makes `ReplaceFileW` refuse the replace).
    /// Round-36 review (J P2, round five): a stock conversion carrying an
    /// explicit key writes the credential under the CONVERTED id's
    /// reference; a failed prefs commit must roll that reference back, not
    /// the fresh incoming id's never-written one (the pre-fix rollback
    /// target left `model:default` orphaned on the keyring). Commit failure
    /// is forced by the read-only data dir (same pattern as the
    /// edit-rotation fixture; unix-only for chmod).
    /// Round-36 review (J P2 + zhuowp P2, round six): a failed stock
    /// conversion's keyring cleanup runs in the transaction's in-lock
    /// recovery hook — and its failure is REPORTED, not swallowed. Under the
    /// lock a concurrent writer cannot convert the same still-persisted
    /// stock row and commit a fresh `model:default` credential between this
    /// save's failure and its cleanup (the stale delete would destroy the
    /// other writer's committed secret while it reports success). The
    /// sequential two-writer tail documents the survived scenario: after the
    /// failed-and-reported conversion, a later writer converts the row
    /// again and its committed secret stands.
    /// Round-36 review (J P2 + zhuowp P2, round eight): a stock conversion
    /// whose retained id exact-matches a SURVIVING cross-family spelling
    /// (synthesized Local `qwen36_35b_256k` + a custom Chat
    /// `QWEN36_35B_256K` at the same endpoint) must be refused BEFORE the
    /// credential write — the command reports failure and the keyring holds
    /// nothing. The carried vision fallback that the retained id would turn
    /// into a self-reference is normalized away.
    #[test]
    fn stock_conversion_conflicting_identity_refuses_before_the_credential_write() {
        let _env_lock = ENV_LOCK.lock().unwrap_or_else(|p| p.into_inner());
        let _home = TempHome::new("add-stock-conflict-precheck");
        let _key = TempEnv::set("MODELS_UNIT_TEST_KEY", "sk-conflict");
        let store = RecordingStore::new();

        // The J witness, constructed platform-independently: the
        // synthesized stock row is pinned to LocalVllm explicitly (the
        // OS-aware default differs), a custom Chat record carries the
        // UPPERCASE spelling of the stock model — never conflicting
        // cross-family, surviving the conversion's row removal.
        let preset = ModelPreset::LocalVllm;
        let stock_model = preset.default_model().to_owned();
        let uppercase = stock_model.to_uppercase();
        UserPrefs::update_transaction(|prefs| {
            prefs.advanced.saved_models.clear();
            prefs.advanced.saved_models.push(SavedModel {
                auth_mode: None,
                id: "default".to_owned(),
                name: stock_model.clone(),
                alias: None,
                preset: ModelPreset::LocalVllm,
                context_window_tokens: None,
                max_output_tokens: None,
                reasoning_effort: None,
                model: stock_model.clone(),
                base_url: preset.default_base_url().to_owned(),
                provider_kind: None,
                vendor: None,
                endpoint_mode: None,
                image_capability_override: Default::default(),
                vision_model_id: None,
                api_key: String::new(),
                credential_ref: None,
                credential_state: CredentialState::Missing,
                has_secret: false,
                credential_action: None,
                first_run_synthesized: true,
            });
            prefs.advanced.active_model_id = Some("default".to_owned());
            Ok(())
        })
        .expect("the LocalVllm stock row is planted");
        assert_ne!(uppercase, stock_model, "fixture needs a case-distinct twin");
        // The SURVIVOR: a custom-family record with the UPPERCASE spelling
        // (exact bytes; cross-family never conflicts with the lowercase
        // stock row, so it lands alongside the synthesized row).
        let _twin = add(
            &store,
            AddModel {
                preset: ModelPreset::OpenaiCompatible,
                name: "Uppercase twin".to_owned(),
                model: uppercase.clone(),
                base_url: preset.default_base_url().to_owned(),
                api_key_env: None,
                api_key_stdin: false,
                context_window: None,
                max_output: None,
                reasoning_effort: None,
                metadata: ModelMetadata::default(),
                set_active: false,
            },
            OutputMode::Human,
        )
        .expect("the cross-family twin lands");

        // The Add: the SAME Local preset as the stock row but the
        // UPPERCASE model — local folding resolves it onto the stock row,
        // the conversion retains id "default", and upsert then compares the
        // RAW uppercase candidate against the surviving custom uppercase
        // record byte-for-byte and refuses.
        let error = add(
            &store,
            AddModel {
                preset,
                name: "Conflict convert".to_owned(),
                model: uppercase,
                base_url: preset.default_base_url().to_owned(),
                api_key_env: Some("MODELS_UNIT_TEST_KEY".to_owned()),
                api_key_stdin: false,
                context_window: None,
                max_output: None,
                reasoning_effort: None,
                metadata: ModelMetadata::default(),
                set_active: false,
            },
            OutputMode::Human,
        )
        .expect_err("the conversion must be refused at the occupied identity");
        assert_eq!(error.exit_code(), ExitCode::Failed);
        assert!(
            error.to_string().contains("converted stock identity"),
            "the refusal must name the converted-stock identity, not the generic occupied-id error: {error}"
        );
        assert!(
            !error.to_string().contains("already exists (id default)"),
            "the pre-write converted-stock guard must beat the upsert fallback: {error}"
        );
        assert!(
            store.operations().iter().all(|op| !op.starts_with("set:")),
            "the refused conversion must not write a credential at all: {:?}",
            store.operations()
        );
        assert!(
            store.entries().is_empty(),
            "the refused conversion must not leave ANY credential write: {:?}",
            store.entries()
        );
    }

    #[test]
    #[cfg(unix)]
    fn stock_conversion_cleanup_reports_its_own_failure() {
        use std::os::unix::fs::PermissionsExt as _;

        let _env_lock = ENV_LOCK.lock().unwrap_or_else(|p| p.into_inner());
        let home = TempHome::new("add-stock-conversion-recovery");
        let _key = TempEnv::set("MODELS_UNIT_TEST_KEY", "sk-writer-a");
        let store = RecordingStore::failing_deletes();

        let preset = ModelPreset::default();
        UserPrefs::load();
        let _earlier = add_model(
            &store,
            "Earlier",
            "earlier-model",
            "http://127.0.0.1:9/v1",
            None,
        );
        assert_eq!(
            UserPrefs::load().advanced.active_model_id.as_deref(),
            Some("default"),
            "fixture: the synthesized stock row starts active"
        );

        std::fs::set_permissions(&*home, std::fs::Permissions::from_mode(0o555))
            .expect("make the data dir read-only");
        let result = add(
            &store,
            AddModel {
                preset,
                name: "Writer A".to_owned(),
                model: preset.default_model().to_owned(),
                base_url: preset.default_base_url().to_owned(),
                api_key_env: Some("MODELS_UNIT_TEST_KEY".to_owned()),
                api_key_stdin: false,
                context_window: None,
                max_output: None,
                reasoning_effort: None,
                metadata: ModelMetadata::default(),
                set_active: false,
            },
            OutputMode::Human,
        );
        std::fs::set_permissions(&*home, std::fs::Permissions::from_mode(0o755))
            .expect("restore the data dir");
        let error = result.expect_err("must fail: the settings commit fails");
        assert_eq!(error.exit_code(), ExitCode::Failed);
        assert!(
            error.to_string().contains(
                "credential recovery failed: removing the failed save's credential failed"
            ),
            "the in-lock cleanup failure must be REPORTED with the save error (the pre-fix path swallowed it): {error}"
        );

        // Two-writer tail: writer B converts the still-persisted stock row
        // again and commits its own credential for the same deterministic
        // reference — with cleanup serialized into the transaction, B's
        // committed secret stands after the earlier failure was reported.
        let _key_b = TempEnv::set("MODELS_UNIT_TEST_KEY", "sk-writer-b");
        let outcome_b = add(
            &store,
            AddModel {
                preset,
                name: "Writer B".to_owned(),
                model: preset.default_model().to_owned(),
                base_url: preset.default_base_url().to_owned(),
                api_key_env: Some("MODELS_UNIT_TEST_KEY".to_owned()),
                api_key_stdin: false,
                context_window: None,
                max_output: None,
                reasoning_effort: None,
                metadata: ModelMetadata::default(),
                set_active: false,
            },
            OutputMode::Human,
        )
        .expect("writer B succeeds: the stock row was still persisted");
        assert_eq!(outcome_b.stdout.trim(), "id: default");
        assert_eq!(
            store.entries(),
            vec!["sk-writer-b".to_owned()],
            "writer B's committed credential must survive writer A's reported failure"
        );
    }

    #[cfg(unix)]
    #[test]
    fn stock_conversion_rollback_deletes_the_converted_reference() {
        use std::os::unix::fs::PermissionsExt as _;

        let _env_lock = ENV_LOCK.lock().unwrap_or_else(|p| p.into_inner());
        let home = TempHome::new("add-stock-conversion-rollback");
        let _key = TempEnv::set("MODELS_UNIT_TEST_KEY", "sk-stock-conversion");
        let store = RecordingStore::new();
        let _ = &store;

        // Seed the synthesized stock row + an earlier model, stock active.
        let preset = ModelPreset::default();
        UserPrefs::load();
        let _earlier = add_model(
            &store,
            "Earlier",
            "earlier-model",
            "http://127.0.0.1:9/v1",
            None,
        );
        assert_eq!(
            UserPrefs::load().advanced.active_model_id.as_deref(),
            Some("default"),
            "fixture: the synthesized stock row starts active"
        );

        // The commit fails after the closure's store.set: read-only data dir.
        std::fs::set_permissions(&*home, std::fs::Permissions::from_mode(0o555))
            .expect("make the data dir read-only");
        let result = add(
            &store,
            AddModel {
                preset,
                name: "Stock conversion".to_owned(),
                model: preset.default_model().to_owned(),
                base_url: preset.default_base_url().to_owned(),
                api_key_env: Some("MODELS_UNIT_TEST_KEY".to_owned()),
                api_key_stdin: false,
                context_window: None,
                max_output: None,
                reasoning_effort: None,
                metadata: ModelMetadata::default(),
                set_active: false,
            },
            OutputMode::Human,
        );
        std::fs::set_permissions(&*home, std::fs::Permissions::from_mode(0o755))
            .expect("restore the data dir");
        let error = result.expect_err("must fail: the settings commit fails");
        assert_eq!(error.exit_code(), ExitCode::Failed);
        assert!(
            store.entries().is_empty(),
            "the rollback must delete the CONVERTED id's reference, not orphan it: {:?}",
            store.entries()
        );
    }

    #[cfg(unix)]
    #[test]
    fn edit_rotation_rollback_restores_the_previous_secret() {
        use std::os::unix::fs::PermissionsExt as _;

        let _env_lock = ENV_LOCK.lock().unwrap_or_else(|p| p.into_inner());
        let _home = TempHome::new("edit-rollback");
        let _old = TempEnv::set("MODELS_UNIT_TEST_KEY", "sk-old");
        let store = RecordingStore::new();

        let id = add_model(
            &store,
            "Rot",
            "M",
            "https://api.deepseek.com",
            Some("MODELS_UNIT_TEST_KEY"),
        );
        let _new = TempEnv::set("MODELS_UNIT_TEST_KEY", "sk-new");
        // The commit must fail while the load still succeeds: read-only on
        // the product data dir blocks the atomic write's staging (`create_new`
        // tmp file) without touching settings.json's readability.
        std::fs::set_permissions(&*_home, std::fs::Permissions::from_mode(0o555))
            .expect("make the data dir read-only");

        // The rotation wrote the new key over the old one; the commit then
        // fails, so the rollback must put the OLD value back.
        let result = edit_credential(&store, &id, Some("MODELS_UNIT_TEST_KEY"), false);
        // Restore write permission first so TempHome's cleanup can delete.
        std::fs::set_permissions(&*_home, std::fs::Permissions::from_mode(0o755))
            .expect("restore the data dir");
        let error = result.expect_err("must fail: the settings commit fails");
        assert_eq!(error.exit_code(), ExitCode::Failed);
        assert_eq!(
            store.entries(),
            vec!["sk-old".to_owned()],
            "rollback must RESTORE the previous secret, not delete it"
        );
    }

    /// An identity-changing edit must not land on ANOTHER record's identity:
    /// the matched-id upsert replaces in place, so without the destination
    /// guard `models edit --model/--base-url` moves A onto B's identity,
    /// leaves a duplicate, and reports success (review P2). The guard fires
    /// BEFORE any credential effect, so a refused edit is a total no-op.
    #[test]
    fn edit_to_an_occupied_identity_conflicts_before_credentials() {
        let _env_lock = ENV_LOCK.lock().unwrap_or_else(|p| p.into_inner());
        let _home = TempHome::new("edit-destination-guard");
        let store = RecordingStore::new();

        let a = add_model(&store, "Alpha", "M1", "https://gateway-a.test", None);
        let b = add_model(&store, "Beta", "M2", "https://gateway-b.test", None);
        assert_ne!(a, b, "two distinct records seeded");

        // Move A onto B's identity via --model/--base-url (no key involved).
        let result = edit(
            &store,
            EditModel {
                id: a.clone(),
                changes: Box::new(ModelEdit {
                    model: Some("M2".to_owned()),
                    base_url: Some("https://gateway-b.test".to_owned()),
                    ..ModelEdit::default()
                }),
                api_key_env: None,
                api_key_stdin: false,
                clear_api_key: false,
                yes: false,
                set_active: false,
            },
            OutputMode::Human,
        );

        let error = result.expect_err("an edit onto an occupied identity must conflict");
        assert_eq!(error.exit_code(), ExitCode::Failed);
        assert!(
            error.to_string().contains("another model already exists"),
            "the error must name the destination conflict: {error}"
        );
        let prefs = UserPrefs::load();
        let kept_a = prefs
            .model_by_id(&a)
            .expect("record A survives the refusal");
        assert_eq!(
            (kept_a.model.as_str(), kept_a.base_url.as_str()),
            ("M1", "https://gateway-a.test"),
            "record A keeps its own identity"
        );
        assert!(prefs.model_by_id(&b).is_some(), "record B is untouched");
        // Three, not two: fresh CLI homes ship the default deepseek-flash
        // record alongside the two seeded here — the refused edit must add
        // no fourth record and no duplicate of either.
        assert_eq!(
            prefs.advanced.saved_models.len(),
            3,
            "the refused edit must not create or duplicate a record"
        );
        assert_eq!(
            prefs
                .advanced
                .saved_models
                .iter()
                .filter(|m| m.model.trim().to_lowercase() == "m2"
                    && m.base_url
                        .trim()
                        .eq_ignore_ascii_case("https://gateway-b.test"))
                .count(),
            1,
            "exactly one record at B's identity"
        );
        assert!(
            store.operations().iter().all(|op| !op.starts_with("set:")),
            "the guard must fire BEFORE any credential effect: {:?}",
            store.operations()
        );
    }

    /// The normalization part of the destination guard (review P2): editing
    /// A to a URL that `normalize_provider_metadata` migrates (the retired
    /// MiniMax origin) must be judged by the FINAL normalized identity —
    /// comparing raw spellings lets the edit pass the guard and then
    /// normalize onto B's already-occupied identity inside the matched-id
    /// upsert, saving a duplicate a direct edit to the current URL is
    /// correctly refused.
    #[test]
    fn edit_to_a_legacy_origin_that_normalizes_onto_an_occupied_identity_conflicts() {
        let _env_lock = ENV_LOCK.lock().unwrap_or_else(|p| p.into_inner());
        let _home = TempHome::new("edit-destination-normalize");
        let store = RecordingStore::new();

        let a = add_model(&store, "Alpha", "M1", "https://gateway-a.test", None);
        let _b = add_model(&store, "Beta", "M2", "https://api.minimaxi.com", None);

        // Edit A onto the LEGACY origin for M2: raw comparison sees a
        // different host, normalization migrates it onto B's identity.
        let result = edit(
            &store,
            EditModel {
                id: a.clone(),
                changes: Box::new(ModelEdit {
                    model: Some("M2".to_owned()),
                    base_url: Some("https://api.minimax.chat".to_owned()),
                    ..ModelEdit::default()
                }),
                api_key_env: None,
                api_key_stdin: false,
                clear_api_key: false,
                yes: false,
                set_active: false,
            },
            OutputMode::Human,
        );

        let error =
            result.expect_err("an edit normalizing onto an occupied identity must conflict");
        assert_eq!(error.exit_code(), ExitCode::Failed);
        assert!(
            error.to_string().contains("another model already exists"),
            "the error must name the destination conflict: {error}"
        );
        let prefs = UserPrefs::load();
        let kept_a = prefs
            .model_by_id(&a)
            .expect("record A survives the refusal");
        assert_eq!(
            (kept_a.model.as_str(), kept_a.base_url.as_str()),
            ("M1", "https://gateway-a.test"),
            "record A keeps its own identity"
        );
        assert_eq!(
            prefs
                .advanced
                .saved_models
                .iter()
                .filter(|m| m.model.trim().to_lowercase() == "m2"
                    && m.base_url
                        .trim()
                        .eq_ignore_ascii_case("https://api.minimaxi.com"))
                .count(),
            1,
            "exactly one record at the normalized minimaxi identity"
        );
        assert!(
            store.operations().iter().all(|op| !op.starts_with("set:")),
            "the guard must fire BEFORE any credential effect: {:?}",
            store.operations()
        );
    }

    /// A Replace whose previous-secret read fails refuses BEFORE any keyring
    /// effect (review P2): proceeding would strand the new key over a secret
    /// the rollback cannot revert, and a later failed commit would leave the
    /// committed model's working credential replaced. The in-lock rollback's
    /// read-error arm intentionally leaves the reference alone, so the only
    /// safe ordering is refusal up front — the same fail-closed shape as the
    /// desktop Replace arm.
    #[test]
    fn edit_replace_refuses_when_the_previous_secret_cannot_be_read() {
        let _env_lock = ENV_LOCK.lock().unwrap_or_else(|p| p.into_inner());
        let _home = TempHome::new("edit-replace-read-error");
        let _key = TempEnv::set("MODELS_UNIT_TEST_KEY", "sk-old");
        let store = RecordingStore::new();

        let id = add_model(
            &store,
            "Rot",
            "M",
            "https://api.deepseek.com",
            Some("MODELS_UNIT_TEST_KEY"),
        );
        let _new = TempEnv::set("MODELS_UNIT_TEST_KEY", "sk-new");
        // A keyring whose reads fail: the Replace arm cannot capture the
        // working secret, so the save must be refused before the overwrite.
        let unreadable = RecordingStore::failing_gets();

        let result = edit_credential(&unreadable, &id, Some("MODELS_UNIT_TEST_KEY"), false);

        let error = result.expect_err("an unreadable previous secret must refuse the replace");
        assert_eq!(error.exit_code(), ExitCode::Failed);
        assert!(
            unreadable
                .operations()
                .iter()
                .all(|op| !op.starts_with("set:")),
            "the refusal must precede the keyring overwrite: {:?}",
            unreadable.operations()
        );
        let prefs = UserPrefs::load();
        let kept = prefs
            .model_by_id(&id)
            .expect("the record survives the refusal");
        assert_eq!(
            kept.credential_state,
            CredentialState::Configured,
            "the working credential posture is untouched"
        );
    }

    #[test]
    fn edit_replace_refuses_when_the_keyring_miss_is_ambiguous() {
        let _env_lock = ENV_LOCK.lock().unwrap_or_else(|p| p.into_inner());
        let _home = TempHome::new("edit-replace-keyring-unreachable");
        let _key = TempEnv::set("MODELS_UNIT_TEST_KEY", "sk-old");
        let store = RecordingStore::new();
        let id = add_model(
            &store,
            "Rot",
            "M",
            "https://api.deepseek.com",
            Some("MODELS_UNIT_TEST_KEY"),
        );
        let _new = TempEnv::set("MODELS_UNIT_TEST_KEY", "sk-new");
        let unreachable = RecordingStore::unreachable_keyring();

        let result = edit_credential(&unreachable, &id, Some("MODELS_UNIT_TEST_KEY"), false);

        let error = result.expect_err("an ambiguous miss must refuse the replacement");
        assert_eq!(error.exit_code(), ExitCode::Failed);
        assert!(error.to_string().contains("OS keyring is unreachable"));
        assert!(
            error.to_string().contains("restore OS keychain access"),
            "the refusal must name the retry-once-reachable remedy: {error}"
        );
        assert!(
            !error.to_string().contains("CODEWHALE_SECRET_BACKEND=file"),
            "the refusal must not recommend file-only retry that shadows keys on heal: {error}"
        );
        assert!(
            unreachable
                .operations()
                .iter()
                .all(|op| !op.starts_with("set:")),
            "the refusal must precede the keyring overwrite: {:?}",
            unreachable.operations()
        );
        assert_eq!(
            UserPrefs::load()
                .model_by_id(&id)
                .expect("the record survives")
                .credential_state,
            CredentialState::Configured,
            "the working credential posture is untouched"
        );
    }

    /// The first-use carve-out of the same gate (review P2, the desktop save
    /// arm's decision shared with the CLI): a record with NO stored
    /// `credential_ref` — the first `edit --api-key` on a keyless
    /// declaration — has nothing to verify on an unreachable keyring, so the
    /// save must proceed through the writable file fallback exactly like the
    /// first-time search set and the fresh add do. The ambiguous-miss refusal
    /// above deliberately fires only on the replacement lane; an
    /// unconditional `Unreachable` refusal here would pass that pin while
    /// blocking the first credential during a keyring outage headless
    /// provisioning needs to ride through, so this pin walks the
    /// reference-less lane on the same unreachable double.
    #[test]
    fn edit_first_credential_succeeds_on_unreachable_keyring_without_a_stored_reference() {
        let _env_lock = ENV_LOCK.lock().unwrap_or_else(|p| p.into_inner());
        let _home = TempHome::new("edit-first-credential-unreachable");
        let _key = TempEnv::set("MODELS_UNIT_TEST_KEY", "sk-first");
        let healthy = RecordingStore::new();
        let id = add_model(&healthy, "FirstKey", "M", "https://api.deepseek.com", None);
        assert!(
            UserPrefs::load()
                .model_by_id(&id)
                .expect("the record persists")
                .credential_ref
                .is_none(),
            "fixture: the record holds no stored credential reference"
        );
        let unreachable = RecordingStore::unreachable_keyring();

        let outcome = edit_credential(&unreachable, &id, Some("MODELS_UNIT_TEST_KEY"), false)
            .expect("a first credential on a reference-less record must proceed");

        assert_eq!(outcome.exit_code, ExitCode::Success);
        assert_eq!(
            unreachable.entries(),
            vec!["sk-first".to_owned()],
            "the secret is stored through the file fallback"
        );
        assert!(
            unreachable
                .operations()
                .iter()
                .any(|op| op.starts_with("set:")),
            "the fallback write actually landed: {:?}",
            unreachable.operations()
        );
        let prefs = UserPrefs::load();
        let saved = prefs
            .model_by_id(&id)
            .expect("the record survives the save");
        assert_eq!(
            saved.credential_state,
            CredentialState::Configured,
            "the persisted posture is configured"
        );
        assert!(
            saved.credential_ref.is_some(),
            "the stored reference is persisted for the NEXT edit's replacement gate"
        );
    }

    /// The carve-out's rollback: when the allowed first save gets past the
    /// capture and the prefs commit then fails, the Absent-shape restore
    /// deletes exactly the fallback write this save made — the prior absent
    /// state is preserved, the same contract the add lane's fresh-key
    /// carve-out runs. The `set:` op pin discriminates the carve-out path
    /// from the refusal lane (a refused save never reaches the write).
    #[cfg(unix)]
    #[test]
    fn edit_first_credential_rollback_deletes_the_fallback_write_on_commit_failure() {
        use std::os::unix::fs::PermissionsExt as _;

        let _env_lock = ENV_LOCK.lock().unwrap_or_else(|p| p.into_inner());
        let _home = TempHome::new("edit-first-credential-rollback");
        let _key = TempEnv::set("MODELS_UNIT_TEST_KEY", "sk-first");
        let healthy = RecordingStore::new();
        let id = add_model(
            &healthy,
            "FirstRollback",
            "M",
            "https://api.deepseek.com",
            None,
        );
        let unreachable = RecordingStore::unreachable_keyring();
        // The commit must fail while the load still succeeds: read-only on
        // the product data dir blocks the atomic write's staging without
        // touching settings.json's readability (the same staging the
        // rotation-rollback pin uses).
        std::fs::set_permissions(&*_home, std::fs::Permissions::from_mode(0o555))
            .expect("make the data dir read-only");

        let result = edit_credential(&unreachable, &id, Some("MODELS_UNIT_TEST_KEY"), false);
        // Restore write permission first so TempHome's cleanup can delete.
        std::fs::set_permissions(&*_home, std::fs::Permissions::from_mode(0o755))
            .expect("restore the data dir");
        let error = result.expect_err("must fail: the settings commit fails");
        assert_eq!(error.exit_code(), ExitCode::Failed);
        assert!(
            unreachable
                .operations()
                .iter()
                .any(|op| op.starts_with("set:")),
            "the carve-out let the write land before the commit failed: {:?}",
            unreachable.operations()
        );
        assert!(
            unreachable.entries().is_empty(),
            "the rollback must delete the failed save's fallback write: {:?}",
            unreachable.entries()
        );
        let prefs = UserPrefs::load();
        let kept = prefs
            .model_by_id(&id)
            .expect("the record survives the failed save");
        assert_eq!(
            kept.credential_state,
            CredentialState::Missing,
            "the failed save must not leave a configured posture behind"
        );
    }

    /// `remove --yes` deletes the model's key through the same seam after the
    /// prefs save — the ordering the module documents and the app's
    /// `delete_model_inner` implements identically.
    #[test]
    fn remove_deletes_the_key_through_the_injected_store() {
        let _env_lock = ENV_LOCK.lock().unwrap_or_else(|p| p.into_inner());
        let _home = TempHome::new("remove-key");
        let _key = TempEnv::set("MODELS_UNIT_TEST_KEY", "sk-remove");
        let store = RecordingStore::new();

        let id = add_model(
            &store,
            "Bye",
            "M",
            "https://api.deepseek.com",
            Some("MODELS_UNIT_TEST_KEY"),
        );

        let outcome = remove(&store, &id, true, OutputMode::Human).expect("remove succeeds");
        assert_eq!(outcome.exit_code, ExitCode::Success);
        assert!(
            store
                .operations()
                .iter()
                .any(|op| op.starts_with("delete:")),
            "remove must delete the key through the injected store"
        );
        assert!(store.entries().is_empty(), "the key must be gone");
        assert!(
            UserPrefs::load().model_by_id(&id).is_none(),
            "the model must be removed from prefs before the keyring delete"
        );
    }

    /// Pins the ordering `remove` documents: the settings commit FIRST, the
    /// keyring delete only AFTER it.
    /// `remove_deletes_the_key_through_the_injected_store` cannot tell a
    /// delete-after-commit from one hoisted above the transaction (the happy
    /// path orders are observationally identical), so this forces the commit
    /// to fail AFTER the closure found the model and captured its reference:
    /// a read-only product data dir blocks the atomic write's staging tmp
    /// file while every read (the up-front min-1 check, the transaction's
    /// load) still succeeds. A hoisted delete would log a `delete:` before
    /// that failure; the deferral must not.
    ///
    /// Unix-only (chmod), the same pattern as
    /// `edit_rotation_rollback_restores_the_previous_secret`: the portable
    /// settings.json-as-a-directory blocker cannot reach the commit here —
    /// with a directory, `load` falls back to defaults and the model lookup
    /// fails before any save happens.
    #[cfg(unix)]
    #[test]
    fn remove_defers_the_keyring_delete_until_after_the_commit() {
        use std::os::unix::fs::PermissionsExt as _;

        let _env_lock = ENV_LOCK.lock().unwrap_or_else(|p| p.into_inner());
        let _home = TempHome::new("remove-order");
        let _first = TempEnv::set("MODELS_UNIT_TEST_KEY", "sk-keep");
        let store = RecordingStore::new();

        // Two models: `remove`'s min-1 rule would reject a lone one before
        // the transaction could ever reach its save. Distinct wire models
        // (r7 review P2): a second keyed add onto the FIRST add's identity
        // is now a conflict — it must not silently overwrite a record the
        // caller did not select.
        let id = add_model(
            &store,
            "Keep",
            "M",
            "https://api.deepseek.com",
            Some("MODELS_UNIT_TEST_KEY"),
        );
        let _second = TempEnv::set("MODELS_UNIT_TEST_KEY", "sk-bye");
        add_model(
            &store,
            "Bye",
            "M2",
            "https://api.deepseek.com",
            Some("MODELS_UNIT_TEST_KEY"),
        );

        // The commit must fail while the loads still succeed: read-only on
        // the product data dir blocks the atomic write's staging (`create_new`
        // tmp file) without touching settings.json's readability.
        std::fs::set_permissions(&*_home, std::fs::Permissions::from_mode(0o555))
            .expect("make the data dir read-only");
        let result = remove(&store, &id, true, OutputMode::Human);
        // Restore write permission first so TempHome's cleanup can delete.
        std::fs::set_permissions(&*_home, std::fs::Permissions::from_mode(0o755))
            .expect("restore the data dir");
        let error = result.expect_err("must fail: the settings commit fails");
        assert_eq!(error.exit_code(), ExitCode::Failed);
        let operations = store.operations();
        assert!(
            !operations.iter().any(|op| op.starts_with("delete:")),
            "the keyring delete is deferred behind the commit; a failed save must not delete: {operations:?}"
        );
        assert!(
            store.entries().contains(&"sk-keep".to_owned()),
            "the secret must survive the failed remove: {:?}",
            store.entries()
        );
    }

    /// The same pin for `edit --clear-api-key`: the record is marked missing
    /// inside the transaction and the keyring delete waits until after the
    /// commit (models.rs documents both). A commit failure must leave the
    /// secret in place with no `delete:` logged — deleting first would strip
    /// a secret the still-configured record references.
    #[cfg(unix)]
    #[test]
    fn edit_clear_defers_the_keyring_delete_until_after_the_commit() {
        use std::os::unix::fs::PermissionsExt as _;

        let _env_lock = ENV_LOCK.lock().unwrap_or_else(|p| p.into_inner());
        let _home = TempHome::new("clear-order");
        let _key = TempEnv::set("MODELS_UNIT_TEST_KEY", "sk-clear");
        let store = RecordingStore::new();

        let id = add_model(
            &store,
            "Clear",
            "M",
            "https://api.deepseek.com",
            Some("MODELS_UNIT_TEST_KEY"),
        );

        // Read-only on the product data dir blocks the commit's staging tmp
        // file while the transaction's load still succeeds (the same pattern
        // as `remove_defers_the_keyring_delete_until_after_the_commit`).
        std::fs::set_permissions(&*_home, std::fs::Permissions::from_mode(0o555))
            .expect("make the data dir read-only");
        let result = edit_credential(&store, &id, None, true);
        // Restore write permission first so TempHome's cleanup can delete.
        std::fs::set_permissions(&*_home, std::fs::Permissions::from_mode(0o755))
            .expect("restore the data dir");
        let error = result.expect_err("must fail: the settings commit fails");
        assert_eq!(error.exit_code, ExitCode::Failed);
        let operations = store.operations();
        assert!(
            !operations.iter().any(|op| op.starts_with("delete:")),
            "the keyring delete is deferred behind the commit; a failed clear must not delete: {operations:?}"
        );
        assert_eq!(
            store.entries(),
            vec!["sk-clear".to_owned()],
            "the secret must survive the failed clear"
        );
    }

    /// `settings search set` stores through the seam with the same
    /// normalization as `models add` (the round-16 finding stored the raw env
    /// value, trailing newline and all), and `--clear` deletes afterwards.
    #[test]
    fn search_set_stores_and_clears_through_the_injected_store() {
        let _env_lock = ENV_LOCK.lock().unwrap_or_else(|p| p.into_inner());
        let _home = TempHome::new("search-key");
        let _key = TempEnv::set("METASO_API_KEY", "sk-search\n");
        let store = RecordingStore::new();

        let outcome = search_set_key(&store, Some("METASO_API_KEY"), false).expect("set succeeds");
        assert!(
            outcome.stdout.contains("credential: configured"),
            "{}",
            outcome.stdout
        );
        assert_eq!(
            store.entries(),
            vec!["sk-search".to_owned()],
            "the stored key must be trimmed like every other credential write"
        );

        let outcome = search_set_key(&store, None, true).expect("clear succeeds");
        assert_eq!(outcome.exit_code, ExitCode::Success);
        assert!(
            store
                .operations()
                .iter()
                .any(|op| op.starts_with("delete:")),
            "clear must delete through the injected store"
        );
        assert!(store.entries().is_empty(), "the search key must be gone");
    }

    /// The same pin for `settings search set --clear` (round-38 review: the
    /// two model lanes had commit-failure defer tests; the search lane, same
    /// shape, had none): the keyring delete waits until after the prefs
    /// commit — a failed save must leave the secret in place with no
    /// `delete:` logged, since the still-present prefs entry references it.
    #[cfg(unix)]
    #[test]
    fn search_clear_defers_the_keyring_delete_until_after_the_commit() {
        use std::os::unix::fs::PermissionsExt as _;

        let _env_lock = ENV_LOCK.lock().unwrap_or_else(|p| p.into_inner());
        let _home = TempHome::new("search-clear-order");
        let _key = TempEnv::set("METASO_API_KEY", "sk-search-defer");
        let store = RecordingStore::new();

        let outcome = search_set_key(&store, Some("METASO_API_KEY"), false).expect("set succeeds");
        assert!(outcome.stdout.contains("credential: configured"));

        // Same failure mechanism as the remove lane: a read-only data dir
        // blocks the atomic write's staging while reads keep working.
        std::fs::set_permissions(&*_home, std::fs::Permissions::from_mode(0o555))
            .expect("make the data dir read-only");
        let result = search_set_key(&store, None, true);
        // Restore write permission first so TempHome's cleanup can delete.
        std::fs::set_permissions(&*_home, std::fs::Permissions::from_mode(0o755))
            .expect("restore the data dir");
        let error = result.expect_err("must fail: the settings commit fails");
        assert_eq!(error.exit_code(), ExitCode::Failed);
        let operations = store.operations();
        assert!(
            !operations.iter().any(|op| op.starts_with("delete:")),
            "the clear's keyring delete is deferred behind the commit; a failed save \
             must not delete: {operations:?}"
        );
        assert!(
            store.entries().contains(&"sk-search-defer".to_owned()),
            "the secret must survive the failed clear: {:?}",
            store.entries()
        );
    }

    /// The search lane's previous-secret capture must read the BACKEND, not
    /// this process's cache (review follow-up): the restore writes whatever
    /// the capture saw, so a stale cached value rolls a peer's rotation back
    /// to a secret that no longer exists anywhere. Regression pin: with the
    /// capture switched back to `get`, the failed commit below restores the
    /// stale `sk-stale` over the peer's `sk-peer`.
    #[cfg(unix)]
    #[test]
    fn search_set_captures_the_previous_secret_from_the_backend() {
        use std::os::unix::fs::PermissionsExt as _;

        let _env_lock = ENV_LOCK.lock().unwrap_or_else(|p| p.into_inner());
        let _home = TempHome::new("search-capture-backend");
        let _old = TempEnv::set("METASO_API_KEY", "sk-stale");
        let store = RecordingStore::new();

        // A peer rotates the same reference right after this process's own
        // write: the shared backend moves to `sk-peer` while this process's
        // cache keeps answering `sk-stale`.
        store.arm_peer_commit_after_set(&SearchProvider::Metaso.credential_reference(), "sk-peer");
        search_set_key(&store, Some("METASO_API_KEY"), false).expect("first set succeeds");
        assert_eq!(
            store.entries(),
            vec!["sk-peer".to_owned()],
            "the peer's rotation must land in the shared backend"
        );

        let _new = TempEnv::set("METASO_API_KEY", "sk-new");
        std::fs::set_permissions(&*_home, std::fs::Permissions::from_mode(0o555))
            .expect("make the data dir read-only");
        let result = search_set_key(&store, Some("METASO_API_KEY"), false);
        std::fs::set_permissions(&*_home, std::fs::Permissions::from_mode(0o755))
            .expect("restore the data dir");

        let error = result.expect_err("must fail: the settings commit fails");
        assert_eq!(error.exit_code(), ExitCode::Failed);
        assert!(
            store
                .operations()
                .iter()
                .any(|op| op.starts_with("get_authoritative:")),
            "the capture must read the backend, not this process's cache: {:?}",
            store.operations()
        );
        assert_eq!(
            store.entries(),
            vec!["sk-peer".to_owned()],
            "the restore must put back what the backend actually held, not this process's stale cache"
        );
    }

    /// A restore that ITSELF fails must be REPORTED, not swallowed (review
    /// round-5): the former local rollback helper discarded the restore
    /// failure, so the user saw only the commit error while the
    /// keyring kept the failed save's secret and prefs referenced the old
    /// one. Staged on the Absent arm: the Metaso reference is verified
    /// absent, the save's write succeeds, the commit fails (read-only data
    /// dir), and the rollback's delete then fails (`failing_deletes`) — the
    /// combined error must name the failure next to the save error, with
    /// the arm named (round-6 review: the Absent arm DELETES, so the clause
    /// must not claim a restore happened).
    #[cfg(unix)]
    #[test]
    fn search_set_rollback_failure_is_surfaced_next_to_the_save_error() {
        use std::os::unix::fs::PermissionsExt as _;

        let _env_lock = ENV_LOCK.lock().unwrap_or_else(|p| p.into_inner());
        let home = TempHome::new("search-restore-failure-surfaced");
        let store = RecordingStore::failing_deletes();
        // A seed record first: it creates settings.json and the lock file
        // the read-only staging below depends on (a fresh home cannot create
        // the lock, and the transaction would fail before the keyring write
        // — the same setup shape the peer-guard tests use). The Metaso
        // reference itself stays ABSENT, so the rollback is the delete arm.
        let _seed = add_model(
            &store,
            "Seed",
            "SeedModel",
            "https://seed.example.com",
            None,
        );
        let _key = TempEnv::set("METASO_API_KEY", "sk-new");

        std::fs::set_permissions(&*home, std::fs::Permissions::from_mode(0o555))
            .expect("make the data dir read-only");
        let result = search_set_key(&store, Some("METASO_API_KEY"), false);
        std::fs::set_permissions(&*home, std::fs::Permissions::from_mode(0o755))
            .expect("restore the data dir");

        let error = result.expect_err("must fail: the settings commit fails");
        assert_eq!(error.exit_code(), ExitCode::Failed);
        assert!(
            error
                .to_string()
                .contains("removing the failed save's credential failed"),
            "the rollback's failed delete must be REPORTED with the save error and named as a \
             removal (the Absent arm deletes; the pre-fix path swallowed it entirely): {error}"
        );
    }

    /// Round-6/51 review: a failed GUARD read inside a commit-failure
    /// restore must be surfaced too, not silently skipped. The silent skip
    /// (`_ => true`) answered a backend read failure with a clean save
    /// error while the keyring may still hold the failed save's secret —
    /// the shared `restore_credential_after_failed_commit`'s peer check
    /// propagates it. Staged on the `search set` lane (the caller that hands
    /// its COMMIT failure to the transaction's in-lock recovery hook, which
    /// runs the shared restore under both prefs locks — round-11 finding
    /// 4b): the Metaso key is seeded with a first set, the second set's
    /// commit fails (read-only data dir), and the
    /// rollback's guard read then fails (`failing_guard_reads_after_set`,
    /// opening after the 2nd set) — the combined error must say the
    /// rollback was skipped, and no restore/delete may have touched the
    /// keyring afterwards.
    #[cfg(unix)]
    #[test]
    fn search_set_rollback_guard_read_failure_is_surfaced_not_skipped() {
        use std::os::unix::fs::PermissionsExt as _;

        let _env_lock = ENV_LOCK.lock().unwrap_or_else(|p| p.into_inner());
        let home = TempHome::new("search-guard-read-failure");
        let store = RecordingStore::failing_guard_reads_after_set(2);

        // Phase 1 on a WRITABLE home: seeds settings.json + the lock file
        // the read-only staging below depends on, and writes the Metaso
        // secret (set #1).
        let _first = TempEnv::set("METASO_API_KEY", "sk-m1");
        search_set_key(&store, Some("METASO_API_KEY"), false)
            .expect("the seeding search set must succeed");

        // Phase 2 on a read-only home: set #2 lands, the commit fails, and
        // the rollback's guard read hits the opened gate.
        let _second = TempEnv::set("METASO_API_KEY", "sk-m2");
        std::fs::set_permissions(&*home, std::fs::Permissions::from_mode(0o555))
            .expect("make the data dir read-only");
        let fault_induced = std::fs::write(home.join(".persist-fault-probe"), b"x").is_err();
        let result = search_set_key(&store, Some("METASO_API_KEY"), false);
        std::fs::set_permissions(&*home, std::fs::Permissions::from_mode(0o755))
            .expect("restore the data dir");
        if !fault_induced {
            eprintln!("skipping persist-fault test: chmod read-only not enforced on this host");
            return;
        }

        let error = result.expect_err("must fail: the settings commit fails");
        assert_eq!(error.exit_code(), ExitCode::Failed);
        assert!(
            error
                .to_string()
                .contains("verifying the failed save's credential also failed"),
            "the failed guard read must be surfaced, not silently skipped: {error}"
        );
        assert!(
            error.to_string().contains("the rollback was skipped"),
            "the message must say the rollback did not run, so the user knows the keyring may \
             still hold the failed save's secret: {error}"
        );
        assert_eq!(
            store.entries(),
            vec!["sk-m2".to_owned()],
            "the skipped rollback must not have restored or deleted anything: the keyring may \
             still hold the failed save's secret"
        );
    }

    /// Round-51 review regression: the Replace lane must capture, overwrite
    /// and roll back at the pointer the STORED record names, not the
    /// synthesized deterministic slot. A legacy record whose `credential_ref`
    /// names a noncanonical slot has its secret rotated in place by a
    /// successful set (the synthesized slot stays untouched —
    /// `resolve_search_key` reads the stored pointer, so a synthesized-slot
    /// write would be invisible to search), and a failed commit restores the
    /// previous legacy value to the LEGACY slot.
    #[cfg(unix)]
    #[test]
    fn search_set_targets_the_stored_pointer_not_the_synthesized_slot() {
        use std::os::unix::fs::PermissionsExt as _;

        let _env_lock = ENV_LOCK.lock().unwrap_or_else(|p| p.into_inner());
        // The ambient environment must not answer the resolver (round-38
        // review item 7): `resolve_search_key` short-circuits on the
        // provider's `env_key_names`, and dropping the temporary override
        // below restores whatever METASO_API_KEY the caller's shell exported
        // — the end-to-end resolve could then fail or pass WITHOUT exercising
        // the saved configuration. Hold an outer unset guard across the whole
        // test (the same isolation the round-16 P2-2 resolver pins use), so
        // the inner override's drop restores UNSET rather than the ambient
        // value, and no ambient secret can leak into a failure message.
        let _isolated_metaso = TempEnv::unset("METASO_API_KEY");
        let home = TempHome::new("search-stored-pointer");
        let store = RecordingStore::new();
        // The legacy writer's shape: same service, a NONCANONICAL account
        // the deterministic `search:metaso` slot does not name.
        let legacy = CredentialReference {
            service: "pinvou3-search-api-key".to_owned(),
            account: "legacy:metaso".to_owned(),
            version: 1,
        };
        let synthesized = CredentialReference::for_search_provider("metaso");
        store
            .state
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .insert(
                (legacy.service.clone(), legacy.account.clone()),
                "sk-legacy".to_owned(),
            );
        UserPrefs::update_transaction(|prefs| {
            let credential = prefs
                .search
                .credentials
                .entry(SearchProvider::Metaso)
                .or_default();
            credential.credential_ref = Some(legacy.clone());
            credential.credential_state = CredentialState::Configured;
            credential.has_secret = true;
            Ok(())
        })
        .expect("plant the legacy search credential");

        // Leg 1: a successful set ROTATES THE LEGACY SLOT in place; the
        // synthesized slot stays untouched and the stored pointer is kept.
        let key = TempEnv::set("METASO_API_KEY", "sk-new");
        let outcome = search_set_key(&store, Some("METASO_API_KEY"), false)
            .expect("the stored-pointer set succeeds");
        assert!(
            outcome.stdout.contains("credential: configured"),
            "the set must report configured: {}",
            outcome.stdout
        );
        {
            let state = store.state.lock().unwrap_or_else(|p| p.into_inner());
            assert_eq!(
                state
                    .get(&(legacy.service.clone(), legacy.account.clone()))
                    .map(String::as_str),
                Some("sk-new"),
                "the legacy slot must be overwritten in place"
            );
            assert!(
                !state.contains_key(&(synthesized.service.clone(), synthesized.account.clone())),
                "the synthesized slot must not be touched: {:?}",
                state.get(&(synthesized.service.clone(), synthesized.account.clone()))
            );
        }
        assert_eq!(
            UserPrefs::load()
                .search
                .credentials
                .get(&SearchProvider::Metaso)
                .and_then(|credential| credential.credential_ref.clone()),
            Some(legacy.clone()),
            "the stored pointer must be kept"
        );
        // End to end: the resolver reads the STORED pointer, so the rotated
        // value is what search would use (the env override is dropped first
        // — the outer unset guard keeps the ambient environment from
        // answering in its place). On failure, report only the result
        // category: rendering {resolved:?} would print the resolved key,
        // which under an ambient leak is the caller's real secret.
        drop(key);
        let resolved = resolve_search_key(&store, SearchProvider::Metaso)
            .expect("the resolver reads the stored pointer");
        let resolved_category = match &resolved {
            ResolvedSearchKey::Key(_) => "Key(..)",
            ResolvedSearchKey::Absent => "Absent",
            ResolvedSearchKey::LegacyUnmigrated => "LegacyUnmigrated",
        };
        assert!(
            matches!(&resolved, ResolvedSearchKey::Key(key) if key == "sk-new"),
            "search must resolve the key at the stored slot from the saved configuration \
             (ambient env is unset), got category {resolved_category} with value redacted"
        );

        // Leg 2: a failed commit on a read-only data dir — the in-lock
        // rollback restores the PREVIOUS value to the LEGACY slot (the old
        // derivation captured and rolled back at the synthesized slot, so
        // the legacy secret would have stayed rotated or been restored to
        // a slot the resolver never reads).
        let _second = TempEnv::set("METASO_API_KEY", "sk-rollback");
        std::fs::set_permissions(&*home, std::fs::Permissions::from_mode(0o555))
            .expect("make the data dir read-only");
        let fault_induced = std::fs::write(home.join(".persist-fault-probe"), b"x").is_err();
        let result = search_set_key(&store, Some("METASO_API_KEY"), false);
        std::fs::set_permissions(&*home, std::fs::Permissions::from_mode(0o755))
            .expect("restore the data dir");
        if !fault_induced {
            eprintln!("skipping persist-fault test: chmod read-only not enforced on this host");
            return;
        }
        let error = result.expect_err("must fail: the settings commit fails");
        assert!(
            error.to_string().contains("save settings failed"),
            "the error must be the commit failure the fault induced: {error}"
        );
        let state = store.state.lock().unwrap_or_else(|p| p.into_inner());
        assert_eq!(
            state
                .get(&(legacy.service.clone(), legacy.account.clone()))
                .map(String::as_str),
            Some("sk-new"),
            "the rollback must restore the previous value at the stored slot, not delete it \
             or write to the synthesized slot"
        );
        assert!(
            !state.contains_key(&(synthesized.service.clone(), synthesized.account.clone())),
            "the synthesized slot must still not exist"
        );
    }

    /// Round-11 finding 4: a CAPTURE-read failure must refuse the whole
    /// write (fail-closed, before any keyring effect). The pre-fix ordering
    /// parked the error in the rollback snapshot and ran `store.set` anyway,
    /// overwriting a secret the rollback's read-error arm deliberately
    /// leaves alone — and the old test `search_set_capture_read_failure_
    /// is_surfaced_next_to_the_save_error` enshrined that unsafe ordering.
    /// Staged with the one-shot `failing_capture_read_after_set(1)`: the
    /// seed (set #1) arms the gate, the second call's CAPTURE read fails
    /// (gate consumed). The read-only data dir stays armed too, proving the
    /// refusal precedes the commit — the error is the capture failure
    /// alone, with no "save settings failed" (the commit never ran) and no
    /// rollback clause, and the old secret is still the only keyring value.
    #[cfg(unix)]
    #[test]
    fn search_set_capture_read_failure_refuses_the_write_before_any_keyring_effect() {
        use std::os::unix::fs::PermissionsExt as _;

        let _env_lock = ENV_LOCK.lock().unwrap_or_else(|p| p.into_inner());
        let home = TempHome::new("search-capture-read-failure");
        let store = RecordingStore::failing_capture_read_after_set(1);

        // Phase 1 on a WRITABLE home: seeds settings.json + the lock file
        // the read-only staging below depends on, and writes the Metaso
        // secret (set #1 arms the gate).
        let _first = TempEnv::set("METASO_API_KEY", "sk-m1");
        search_set_key(&store, Some("METASO_API_KEY"), false)
            .expect("the seeding search set must succeed");
        assert_eq!(store.entries(), vec!["sk-m1".to_owned()]);

        // Phase 2 on a read-only home: the capture read fails (one-shot gate
        // consumed) and the write must be refused before the commit — which
        // would fail anyway on the read-only dir, so surfacing anything
        // save-shaped would prove the keyring write ran first.
        let _second = TempEnv::set("METASO_API_KEY", "sk-m2");
        std::fs::set_permissions(&*home, std::fs::Permissions::from_mode(0o555))
            .expect("make the data dir read-only");
        let result = search_set_key(&store, Some("METASO_API_KEY"), false);
        std::fs::set_permissions(&*home, std::fs::Permissions::from_mode(0o755))
            .expect("restore the data dir");

        let error = result.expect_err("the failed capture must refuse the write");
        assert_eq!(error.exit_code(), ExitCode::Failed);
        assert!(
            error.to_string().contains("keyring unavailable"),
            "the capture read failure itself must surface: {error}"
        );
        assert!(
            !error.to_string().contains("save settings failed"),
            "the refusal must precede the commit — no save attempt may have run: {error}"
        );
        assert!(
            !error.to_string().contains("rollback"),
            "nothing was written, so no rollback clause may appear: {error}"
        );
        assert_eq!(
            store.entries(),
            vec!["sk-m1".to_owned()],
            "no keyring write may happen after a failed capture: the old secret must survive \
             untouched"
        );
    }

    /// The `models edit` verified-absence gate
    /// (`edit_replace_refuses_when_the_keyring_miss_is_ambiguous`) mirrored
    /// onto the `search set` Replace lane: with the OS keyring unreachable, a
    /// capture MISS is not "no previous credential" — the file fallback
    /// answers "absent" while the secret itself sits in the keyring this
    /// process cannot reach, so the overwrite would strand the new key under
    /// a reference whose true previous value the rollback cannot know, and
    /// after the keyring heals the old secret silently shadows the just-set
    /// key. Staged exactly like the edit pin: the seed configures the
    /// provider against a healthy store, the refusing call runs against an
    /// `unreachable_keyring()` double whose reads miss.
    #[test]
    fn search_set_replace_refuses_when_the_keyring_miss_is_ambiguous() {
        let _env_lock = ENV_LOCK.lock().unwrap_or_else(|p| p.into_inner());
        let _home = TempHome::new("search-replace-keyring-unreachable");
        let _key = TempEnv::set("METASO_API_KEY", "sk-old");
        let store = RecordingStore::new();
        search_set_key(&store, Some("METASO_API_KEY"), false)
            .expect("the seeding search set must succeed");
        let _new = TempEnv::set("METASO_API_KEY", "sk-new");
        let unreachable = RecordingStore::unreachable_keyring();

        let result = search_set_key(&unreachable, Some("METASO_API_KEY"), false);

        let error = result.expect_err("an ambiguous miss must refuse the replacement");
        assert_eq!(error.exit_code(), ExitCode::Failed);
        assert!(error.to_string().contains("OS keyring is unreachable"));
        assert!(
            error.to_string().contains("restore OS keychain access"),
            "the refusal must name restoring OS keychain access and retrying: {error}"
        );
        assert!(
            !error.to_string().contains("CODEWHALE_SECRET_BACKEND=file"),
            "the refusal must not recommend file-only retry that shadows keys on heal: {error}"
        );
        assert!(
            unreachable
                .operations()
                .iter()
                .all(|op| !op.starts_with("set:")),
            "the refusal must precede the keyring overwrite: {:?}",
            unreachable.operations()
        );
        assert_eq!(
            UserPrefs::load()
                .search
                .credentials
                .get(&SearchProvider::Metaso)
                .expect("the provider entry survives")
                .credential_state,
            CredentialState::Configured,
            "the working credential posture is untouched"
        );
    }

    #[test]
    fn fallback_some_on_unreachable_keyring_refuses_edit_and_search_set_replace() {
        let _env_lock = ENV_LOCK.lock().unwrap_or_else(|p| p.into_inner());
        let _home = TempHome::new("fallback-some-unreachable-replace");
        let _key = TempEnv::set("MODELS_UNIT_TEST_KEY", "sk-old");
        let store = RecordingStore::new();
        let id = add_model(
            &store,
            "FallbackSome",
            "M",
            "https://api.deepseek.com",
            Some("MODELS_UNIT_TEST_KEY"),
        );
        let model_ref = CredentialReference::for_model(&id);
        let _metaso = TempEnv::set("METASO_API_KEY", "sk-search-old");
        search_set_key(&store, Some("METASO_API_KEY"), false)
            .expect("seed search key succeeds on healthy store");
        let search_ref = SearchProvider::Metaso.credential_reference();

        let _new = TempEnv::set("MODELS_UNIT_TEST_KEY", "sk-new");
        let unreachable = RecordingStore::unreachable_keyring();
        {
            let mut state = unreachable.state.lock().unwrap_or_else(|p| p.into_inner());
            state.insert(
                (model_ref.service.clone(), model_ref.account.clone()),
                "sk-file-fallback-model".to_string(),
            );
            state.insert(
                (search_ref.service.clone(), search_ref.account.clone()),
                "sk-file-fallback-search".to_string(),
            );
        }

        let edit_err = edit_credential(&unreachable, &id, Some("MODELS_UNIT_TEST_KEY"), false)
            .expect_err("edit Replace must refuse on fallback Some + unreachable keyring");
        assert!(edit_err.to_string().contains("OS keyring is unreachable"));

        let _search_new = TempEnv::set("METASO_API_KEY", "sk-search-new");
        let search_err = search_set_key(&unreachable, Some("METASO_API_KEY"), false)
            .expect_err("search set Replace must refuse on fallback Some + unreachable keyring");
        assert!(search_err.to_string().contains("OS keyring is unreachable"));
        assert!(
            unreachable
                .operations()
                .iter()
                .all(|op| !op.starts_with("set:")),
            "refusal must precede any keyring/fallback write: {:?}",
            unreachable.operations()
        );
    }

    /// Round-10 review P2-8: a FIRST-TIME `search set` — the provider has
    /// never been configured, so there is no stored `credential_ref` and no
    /// previous credential to capture — must keep SUCCEEDING against an
    /// unreachable keyring via the file fallback. The ambiguous-miss gate
    /// above deliberately fires only on the replace lane; a hypothetical
    /// over-broad tightening that refuses every unreachable miss would pass
    /// CI against that pin while breaking headless provisioning, so this pin
    /// walks the first-time lane on the same unreachable double.
    #[test]
    fn search_set_first_time_succeeds_on_unreachable_keyring() {
        let _env_lock = ENV_LOCK.lock().unwrap_or_else(|p| p.into_inner());
        let _home = TempHome::new("search-first-time-keyring-unreachable");
        let _key = TempEnv::set("METASO_API_KEY", "sk-fresh");
        let unreachable = RecordingStore::unreachable_keyring();

        // No seeding set: the Metaso entry does not exist yet, so the gate
        // precondition ("the provider being replaced holds a stored
        // credential reference") is false and the capture miss is trusted.
        let outcome = search_set_key(&unreachable, Some("METASO_API_KEY"), false)
            .expect("a first-time set has nothing to verify and must succeed");

        assert_eq!(outcome.exit_code, ExitCode::Success);
        assert!(
            outcome.stdout.contains("credential: configured"),
            "the first-time set reports the configured posture: {}",
            outcome.stdout
        );
        assert_eq!(
            unreachable.entries(),
            vec!["sk-fresh".to_owned()],
            "the secret is stored through the file fallback"
        );
        assert!(
            unreachable
                .operations()
                .iter()
                .any(|op| op.starts_with("set:")),
            "the keyring write actually landed: {:?}",
            unreachable.operations()
        );
        let prefs = UserPrefs::load();
        let credential = prefs
            .search
            .credentials
            .get(&SearchProvider::Metaso)
            .expect("the provider entry is created");
        assert_eq!(
            credential.credential_state,
            CredentialState::Configured,
            "the persisted posture is configured"
        );
        assert!(
            credential.credential_ref.is_some(),
            "the stored reference is persisted for the NEXT set's replace gate"
        );
    }

    /// Round-11 finding 4b mirror of the edit lane's
    /// `edit_commit_failure_restore_propagation_is_pinned`: the in-lock
    /// recovery hook's RESTORE failure must reach the combined error the
    /// prefs recovery wrapper produces. Staged with
    /// `failing_sets_from_set(2)`: the seed (set #1) and the failing
    /// transaction's own write (set #2) succeed, the commit fails at the
    /// read-only data dir, and the hook's restore set (the 3rd) fails —
    /// its error is appended to the save error, never swallowed.
    #[cfg(unix)]
    #[test]
    fn search_set_commit_failure_restore_propagation_is_pinned() {
        use std::os::unix::fs::PermissionsExt as _;

        let _env_lock = ENV_LOCK.lock().unwrap_or_else(|p| p.into_inner());
        let home = TempHome::new("search-restore-propagation");
        let store = RecordingStore::failing_sets_from_set(2);

        // Phase 1 on a WRITABLE home: seeds settings.json + the lock file
        // the read-only staging below depends on, and writes the Metaso
        // secret (set #1).
        let _first = TempEnv::set("METASO_API_KEY", "sk-m1");
        search_set_key(&store, Some("METASO_API_KEY"), false)
            .expect("the seeding search set must succeed");

        // Phase 2 on a read-only home: set #2 (the failed save's own write)
        // lands, the commit fails, and the hook's restore set (the 3rd)
        // fails.
        let _second = TempEnv::set("METASO_API_KEY", "sk-m2");
        std::fs::set_permissions(&*home, std::fs::Permissions::from_mode(0o555))
            .expect("make the data dir read-only");
        let result = search_set_key(&store, Some("METASO_API_KEY"), false);
        std::fs::set_permissions(&*home, std::fs::Permissions::from_mode(0o755))
            .expect("restore the data dir");

        let error = result.expect_err("must fail: the settings commit fails");
        assert_eq!(error.exit_code(), ExitCode::Failed);
        assert!(
            error
                .to_string()
                .contains("credential recovery failed: restoring the previous credential failed"),
            "the hook's failed restore must reach the combined error (the hook's own clause \
             names the arm): {error}"
        );
        assert_eq!(
            store.entries(),
            vec!["sk-m2".to_owned()],
            "the failed restore leaves the failed save's key in place (the surfaced error says so)"
        );
    }

    /// Round-6 review: the edit lane's commit-failure hook must keep
    /// PROPAGATING a failed restore (the lane-6 review found this lane's
    /// two failure surfaces unpinned — reverting the hook's `?` to a
    /// swallow kept every other pin green). Staged with
    /// `failing_sets_from_set`: the seed and the transaction's own write
    /// succeed, the commit fails at the read-only data dir, and the hook's
    /// restore set fails — its error must reach the combined message the
    /// prefs recovery wrapper produces.
    #[cfg(unix)]
    #[test]
    fn edit_commit_failure_restore_propagation_is_pinned() {
        use std::os::unix::fs::PermissionsExt as _;

        let _env_lock = ENV_LOCK.lock().unwrap_or_else(|p| p.into_inner());
        let home = TempHome::new("edit-restore-failure-surfaced");
        let _old = TempEnv::set("MODELS_UNIT_TEST_KEY", "sk-old");
        // The seed's set and the failing transaction's own write must
        // succeed; the hook's restore set (the 3rd) fails.
        let store = RecordingStore::failing_sets_from_set(2);

        let id = add_model(
            &store,
            "Rot",
            "M",
            "https://api.deepseek.com",
            Some("MODELS_UNIT_TEST_KEY"),
        );
        let _new = TempEnv::set("MODELS_UNIT_TEST_KEY", "sk-new");
        std::fs::set_permissions(&*home, std::fs::Permissions::from_mode(0o555))
            .expect("make the data dir read-only");

        let result = edit_credential(&store, &id, Some("MODELS_UNIT_TEST_KEY"), false);
        std::fs::set_permissions(&*home, std::fs::Permissions::from_mode(0o755))
            .expect("restore the data dir");

        let error = result.expect_err("must fail: the settings commit fails");
        assert_eq!(error.exit_code(), ExitCode::Failed);
        assert!(
            error
                .to_string()
                .contains("credential recovery failed: restoring the previous credential failed"),
            "the hook's failed restore must reach the combined error (the hook's own clause \
             names the arm): {error}"
        );
    }

    /// Round-7 review: the edit lane's commit-failure HOOK must surface a
    /// failed GUARD read as a SKIPPED rollback too — the arm reused the
    /// restore wording and misdescribed a skipped rollback as a failed
    /// restore. Staged like the propagation pin, but with
    /// `failing_guard_reads_after_set`: the seed (set #1) and the
    /// transaction's own replacement write (set #2) succeed, the commit
    /// fails at the read-only data dir, and the hook's authoritative guard
    /// read hits the opened gate — the combined error must say the
    /// rollback was skipped (not "restoring ... failed") and the keyring
    /// must still hold the failed save's secret.
    #[cfg(unix)]
    #[test]
    fn edit_commit_failure_guard_read_failure_is_surfaced_not_skipped() {
        use std::os::unix::fs::PermissionsExt as _;

        let _env_lock = ENV_LOCK.lock().unwrap_or_else(|p| p.into_inner());
        let home = TempHome::new("edit-guard-read-failure-surfaced");
        let _old = TempEnv::set("MODELS_UNIT_TEST_KEY", "sk-old");
        // The seed's set (#1) and the failing transaction's own write (#2)
        // must succeed; the hook's guard read then hits the opened gate.
        let store = RecordingStore::failing_guard_reads_after_set(2);

        let id = add_model(
            &store,
            "Rot",
            "M",
            "https://api.deepseek.com",
            Some("MODELS_UNIT_TEST_KEY"),
        );
        let _new = TempEnv::set("MODELS_UNIT_TEST_KEY", "sk-new");
        std::fs::set_permissions(&*home, std::fs::Permissions::from_mode(0o555))
            .expect("make the data dir read-only");

        let result = edit_credential(&store, &id, Some("MODELS_UNIT_TEST_KEY"), false);
        std::fs::set_permissions(&*home, std::fs::Permissions::from_mode(0o755))
            .expect("restore the data dir");

        let error = result.expect_err("must fail: the settings commit fails");
        assert_eq!(error.exit_code(), ExitCode::Failed);
        assert!(
            error
                .to_string()
                .contains("verifying the failed save's credential also failed"),
            "the failed guard read must be surfaced as a skipped rollback: {error}"
        );
        assert!(
            error.to_string().contains("the rollback was skipped"),
            "the message must say the rollback did not run, so the user knows the keyring may \
             still hold the failed save's secret: {error}"
        );
        assert!(
            !error
                .to_string()
                .contains("restoring the previous credential failed"),
            "the guard arm must not masquerade as a restore failure (the unqualified wording; \
             the transaction combinator's own 'also failed' prefix is a separate, disclosed \
             composition artifact): {error}"
        );
        assert_eq!(
            store.entries(),
            vec!["sk-new".to_owned()],
            "the skipped rollback must leave the failed save's secret in place"
        );
    }

    /// Round-49 review: with the OS keyring unreachable, a `get` MISS is not
    /// "no key" — the honest resolver must fail the probe lanes as
    /// `credential_unavailable` instead of letting the miss masquerade as an
    /// absent credential. `models test` used to probe with an empty key (the
    /// endpoint's 401 then reported `auth_invalid`); the probe-local lanes
    /// used to degrade to an anonymous probe or claim "no stored api key".
    /// The store is forced into exactly the ambiguous state through the
    /// injectable seam (a stored `credential_ref` whose value reads back
    /// absent while `os_keyring_unreachable` is true); no network is
    /// touched, because the verdict short-circuits before any request.
    #[test]
    fn probe_lanes_report_credential_unavailable_when_the_keyring_is_unreachable() {
        let _env_lock = ENV_LOCK.lock().unwrap_or_else(|p| p.into_inner());
        let _home = TempHome::new("probe-unreachable");
        let _key = TempEnv::set("MODELS_UNIT_TEST_KEY", "sk-unreachable");
        let store = RecordingStore::unreachable_keyring();

        // A loopback base_url so the probe-local lane's loopback gate passes
        // and the failure is attributable to the resolver alone.
        let id = add_model(
            &store,
            "Unreachable",
            "M",
            "http://127.0.0.1:8000/v1",
            Some("MODELS_UNIT_TEST_KEY"),
        );
        assert!(
            UserPrefs::load()
                .model_by_id(&id)
                .expect("model persisted")
                .credential_ref
                .is_some(),
            "the fixture must hold a stored credential reference"
        );
        // Empty THIS process's view of the reference: under an unreachable
        // keyring the file fallback answers the miss, which is exactly the
        // "absent vs unreadable" ambiguity the honest resolver exists for.
        // Both views are cleared: the shared backend AND the process-local
        // cache a plain `get` serves from (the double now models that
        // boundary, so clearing only the backend would leave the warm
        // cached value readable and defeat the fixture).
        store
            .state
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .clear();
        store
            .cache
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .clear();

        // `models test`: a probe RESULT, not a crash — single-line stdout
        // row with `credential_unavailable`, exit 1, and no `auth_invalid`.
        let outcome =
            test_connection(&store, &id, OutputMode::Human).expect("a completed probe outcome");
        assert_eq!(outcome.exit_code, ExitCode::Failed);
        assert!(
            outcome.stdout.contains("credential_unavailable"),
            "the verdict must name the unreachable keyring: {}",
            outcome.stdout
        );
        assert!(
            !outcome.stdout.contains("auth_invalid"),
            "an unreachable keyring must not masquerade as a rejected key: {}",
            outcome.stdout
        );

        // probe-local's active-model arm fails the same way instead of
        // silently probing anonymously (which would misclassify the server).
        use_model(&id, OutputMode::Human).expect("use succeeds");
        let error = probe_local(&store, None, None, None, OutputMode::Human)
            .expect_err("must fail: the keyring holding the key is unreachable");
        assert_eq!(error.exit_code(), ExitCode::Failed);
        assert!(
            error.to_string().contains("credential_unavailable"),
            "the refusal must name the credential: {error}"
        );

        // probe-local's named-model arm (`--model ID`) rides the same honest
        // resolver: the failure says the credential cannot be verified, not
        // that no key was ever stored.
        let error = probe_local(
            &store,
            Some("http://127.0.0.1:8000/v1"),
            None,
            Some(&id),
            OutputMode::Human,
        )
        .expect_err("must fail: the keyring holding the key is unreachable");
        assert_eq!(error.exit_code(), ExitCode::Failed);
        assert!(
            error.to_string().contains("credential_unavailable"),
            "the refusal must name the credential: {error}"
        );

        // Round-50 review: the search-test lane rides the same honest-miss
        // rule — a stored-but-unreachable search key used to report the
        // false `no_api_key` verdict (the one lane the round-49 rollout
        // skipped); it must fail as `credential_unavailable` like every
        // other lane.
        let outcome = search_set_key(&store, Some("MODELS_UNIT_TEST_KEY"), false)
            .expect("search set succeeds");
        assert!(
            outcome.stdout.contains("credential: configured"),
            "{}",
            outcome.stdout
        );
        store
            .state
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .clear();
        // The process-local cache a plain `get` serves from must be emptied
        // with the backend, or the warm value stays readable and the
        // honest-miss fixture is defeated.
        store
            .cache
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .clear();
        let outcome = search_test(&store, SearchProvider::Metaso, OutputMode::Human)
            .expect("a completed probe outcome");
        assert_eq!(outcome.exit_code, ExitCode::Failed);
        assert!(
            outcome.stdout.contains("credential_unavailable"),
            "the verdict must name the unreachable keyring: {}",
            outcome.stdout
        );
        assert!(
            !outcome.stdout.contains("no_api_key"),
            "an unreachable keyring must not masquerade as a missing key: {}",
            outcome.stdout
        );

        // Round-51 review: `show --reveal-key` rides the same honest
        // resolver — with the keyring unreachable it must fail naming the
        // credential instead of printing the false `api_key: (not stored)`
        // / `credential_state: missing` block.
        let error = show(&store, &id, true, OutputMode::Human)
            .expect_err("must fail: the keyring holding the key is unreachable");
        assert_eq!(error.exit_code(), ExitCode::Failed);
        assert!(
            error.to_string().contains("credential_unavailable"),
            "the refusal must name the credential: {error}"
        );
    }

    /// Keyless parity with the GUI probe ladder: a record that declares the
    /// endpoint keyless (`auth_mode = "none"`) must probe credential-free
    /// even when a residual stored credential exists (hand-edited
    /// settings.json can carry both) — `models test` must validate the
    /// posture the engine will reproduce, not attach the stale secret.
    #[test]
    fn models_test_probes_credential_free_under_keyless_declaration() {
        let _env_lock = ENV_LOCK.lock().unwrap_or_else(|p| p.into_inner());
        let _home = TempHome::new("probe-keyless-declaration");
        let _key = TempEnv::set("MODELS_UNIT_TEST_KEY", "sk-residual-stored");
        let store = RecordingStore::new();

        // Port 9 (discard) refuses fast: the probe completes offline either
        // way, so the verdict difference is attributable to the guard alone.
        let id = add_model(
            &store,
            "Keyless",
            "M",
            "http://127.0.0.1:9/v1",
            Some("MODELS_UNIT_TEST_KEY"),
        );
        assert!(
            UserPrefs::load()
                .model_by_id(&id)
                .expect("model persisted")
                .credential_ref
                .is_some(),
            "the fixture must hold a stored credential reference"
        );
        // Declare the endpoint keyless behind the saved record's back
        // (hand-edited settings.json shape; the CLI has no toggle).
        UserPrefs::update_transaction(|prefs| {
            if let Some(record) = prefs
                .advanced
                .saved_models
                .iter_mut()
                .find(|model| model.id == id)
            {
                record.auth_mode = Some("none".to_string());
            }
            Ok(())
        })
        .expect("keyless declaration should save");

        let outcome =
            test_connection(&store, &id, OutputMode::Human).expect("a completed probe outcome");
        let operations = store.operations();
        assert!(
            !operations.iter().any(|op| op.starts_with("get:")),
            "the probe must not read the stored credential for a keyless-declared record: {operations:?}"
        );
        assert!(
            !outcome.stdout.contains("credential_unavailable"),
            "the declaration must bypass credential resolution entirely: {}",
            outcome.stdout
        );

        // Reverse leg: the same record without the declaration resolves and
        // uses the stored credential as before (no over-suppression).
        UserPrefs::update_transaction(|prefs| {
            if let Some(record) = prefs
                .advanced
                .saved_models
                .iter_mut()
                .find(|model| model.id == id)
            {
                record.auth_mode = None;
            }
            Ok(())
        })
        .expect("declaration clear should save");
        let _ = test_connection(&store, &id, OutputMode::Human).expect("a completed probe outcome");
        let operations = store.operations();
        assert!(
            operations.iter().any(|op| op.starts_with("get:")),
            "an undeclared record keeps the stored-credential resolution: {operations:?}"
        );
    }

    /// Round-5 review: `models probe-local` resolves the stored credential
    /// with NO keyless consult on both its lanes — a declared record with a
    /// residual credential (hand-edited settings.json) presented the secret
    /// to the endpoint, and the `--model` lane hard-failed "no stored api
    /// key" on a CLEAN declared record (the exact state a keyless user is
    /// in). Both lanes must now short-circuit to an anonymous probe before
    /// any store read, while undeclared records keep the honest-resolver
    /// behavior (including the missing-key error).
    #[test]
    fn models_probe_local_honors_keyless_declaration() {
        let _env_lock = ENV_LOCK.lock().unwrap_or_else(|p| p.into_inner());
        let _home = TempHome::new("probe-local-keyless-declaration");
        let _key = TempEnv::set("MODELS_UNIT_TEST_KEY", "sk-residual-stored");
        let store = RecordingStore::new();

        // Port 9 (discard) refuses fast: both lanes complete offline either
        // way, so the verdict difference is attributable to the guard alone.
        let id = add_model(
            &store,
            "Keyless",
            "M",
            "http://127.0.0.1:9/v1",
            Some("MODELS_UNIT_TEST_KEY"),
        );
        UserPrefs::update_transaction(|prefs| {
            if let Some(record) = prefs
                .advanced
                .saved_models
                .iter_mut()
                .find(|model| model.id == id)
            {
                record.auth_mode = Some("none".to_string());
            }
            Ok(())
        })
        .expect("keyless declaration should save");

        // `--model` lane: credential-free, and NO missing-key hard-fail —
        // a declared record proceeds anonymously like the active lane.
        let before = store.operations().len();
        let outcome = probe_local(
            &store,
            Some("http://127.0.0.1:9/v1"),
            None,
            Some(&id),
            OutputMode::Json,
        )
        .expect("a declared record probes anonymously, not a missing-key error");
        let operations = &store.operations()[before..];
        assert!(
            !operations.iter().any(|op| op.starts_with("get:")),
            "the --model lane must not read the stored credential under a declaration: {operations:?}"
        );
        assert!(
            !outcome.stdout.contains("has no stored api key"),
            "the declaration must bypass the missing-key error: {}",
            outcome.stdout
        );

        // Active-model lane: credential-free resolution as well.
        use_model(&id, OutputMode::Human).expect("use succeeds");
        let before = store.operations().len();
        probe_local(&store, None, None, None, OutputMode::Json)
            .expect("the active lane probes anonymously under a declaration");
        let operations = &store.operations()[before..];
        assert!(
            !operations.iter().any(|op| op.starts_with("get:")),
            "the active lane must not read the stored credential under a declaration: {operations:?}"
        );

        // Round-7 review: the documented precedence — an explicit probe-time
        // key outranks even the declaration (the record posture governs
        // stored credentials, not deliberate probe overrides) — had no pin.
        // Wire-level against the mock: the bearer must reach the endpoint,
        // and the store must stay untouched (the override arm reads the env
        // var, not the keyring).
        let mock = spawn_probe_mock(&[("/v1/models", 404, "{}"), ("/models", 404, "{}")]);
        UserPrefs::update_transaction(|prefs| {
            if let Some(record) = prefs
                .advanced
                .saved_models
                .iter_mut()
                .find(|model| model.id == id)
            {
                record.base_url = mock.base_url.clone();
            }
            Ok(())
        })
        .expect("repointing the record at the mock should save");
        let before = store.operations().len();
        probe_local(
            &store,
            None,
            Some("MODELS_UNIT_TEST_KEY"),
            None,
            OutputMode::Json,
        )
        .expect("the explicit-key probe completes against the mock");
        let operations = &store.operations()[before..];
        assert!(
            !operations.iter().any(|op| op.starts_with("get:")),
            "the explicit key rides the override arm, not a store read: {operations:?}"
        );
        assert!(
            mock.auth
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .values()
                .any(|value| value == "Bearer sk-residual-stored"),
            "an explicit probe-time key outranks the keyless declaration on the wire"
        );

        // Reverse leg: clear the declaration and both lanes resolve (and
        // use) the stored credential again — no over-suppression.
        UserPrefs::update_transaction(|prefs| {
            if let Some(record) = prefs
                .advanced
                .saved_models
                .iter_mut()
                .find(|model| model.id == id)
            {
                record.auth_mode = None;
            }
            Ok(())
        })
        .expect("declaration clear should save");
        let before = store.operations().len();
        probe_local(&store, None, None, None, OutputMode::Json).expect("a completed probe outcome");
        let operations = &store.operations()[before..];
        assert!(
            operations.iter().any(|op| op.starts_with("get:")),
            "an undeclared record keeps the stored-credential resolution: {operations:?}"
        );
    }

    /// Round-5 review: `model_entry_json` claimed field parity with the
    /// GUI's flattened `ModelListItem`, but omitted `auth_mode` — a
    /// declared record's credential-free probe behavior had no visible
    /// cause in `models list`/`show`. The posture flag (not secret
    /// material) now rides the JSON rows and the `show` human block
    /// (rendered only when set, like the round-40 metadata fields).
    #[test]
    fn models_list_and_show_expose_the_keyless_declaration() {
        let _env_lock = ENV_LOCK.lock().unwrap_or_else(|p| p.into_inner());
        let _home = TempHome::new("models-json-auth-mode");
        let store = RecordingStore::new();
        let id = add_model(&store, "Keyless", "M", "http://127.0.0.1:9/v1", None);
        UserPrefs::update_transaction(|prefs| {
            if let Some(record) = prefs
                .advanced
                .saved_models
                .iter_mut()
                .find(|model| model.id == id)
            {
                record.auth_mode = Some("none".to_string());
            }
            Ok(())
        })
        .expect("keyless declaration should save");

        let outcome = list(&store, OutputMode::Json).expect("list succeeds");
        let value: serde_json::Value = serde_json::from_str(&outcome.stdout).expect("json");
        let row = value["models"]
            .as_array()
            .expect("rows")
            .iter()
            .find(|row| row["id"] == serde_json::json!(id))
            .expect("the added row renders");
        assert_eq!(
            row["auth_mode"],
            serde_json::json!("none"),
            "the JSON row must carry the declaration (GUI DTO parity)"
        );

        let outcome = show(&store, &id, false, OutputMode::Json).expect("show succeeds");
        let value: serde_json::Value = serde_json::from_str(&outcome.stdout).expect("json");
        assert_eq!(value["auth_mode"], serde_json::json!("none"));

        // Human block: rendered when set, absent for undeclared rows.
        let outcome = show(&store, &id, false, OutputMode::Human).expect("show succeeds");
        assert!(
            outcome.stdout.contains("auth_mode: none"),
            "the human block must surface the declaration: {}",
            outcome.stdout
        );
        let other = add_model(&store, "Plain", "M", "http://127.0.0.1:10/v1", None);
        let outcome = show(&store, &other, false, OutputMode::Human).expect("show succeeds");
        assert!(
            !outcome.stdout.contains("auth_mode"),
            "an undeclared record renders no auth_mode line: {}",
            outcome.stdout
        );
    }

    /// Round-7 review: `edit` was the one CLI writer that could persist the
    /// declared+configured dual state the GUI's `apply_model_credential`
    /// intercept exists to prevent — an explicit key replacement onto a
    /// hand-declared record stored the secret while `auth_mode: "none"`
    /// stayed (inert under the read-side guards, but a self-contradictory
    /// record shape the GUI can never produce). An explicit replacement is
    /// the caller deliberately re-authenticating the endpoint, so the stale
    /// declaration yields (the same explicit-key-outranks-declaration
    /// precedence the probe lanes document). Round-51 review: an ordinary
    /// keep-existing edit preserves any residual stored credential
    /// (`edit_of_a_keyless_record_preserves_the_stored_credential_until_explicit_clear`);
    /// this test's keep-existing segment exercises the plain carry-over
    /// after phase 1's explicit replacement already cleared the declaration.
    #[test]
    fn models_edit_yields_keyless_declaration_to_explicit_key() {
        let _env_lock = ENV_LOCK.lock().unwrap_or_else(|p| p.into_inner());
        let _home = TempHome::new("edit-keyless-yield");
        let _key = TempEnv::set("MODELS_UNIT_TEST_KEY", "sk-explicit-replacement");
        let store = RecordingStore::new();

        let id = add_model(
            &store,
            "Keyless",
            "M",
            "http://127.0.0.1:9/v1",
            Some("MODELS_UNIT_TEST_KEY"),
        );
        // Hand-edited settings.json shape: declaration + residual credential.
        UserPrefs::update_transaction(|prefs| {
            if let Some(record) = prefs
                .advanced
                .saved_models
                .iter_mut()
                .find(|model| model.id == id)
            {
                record.auth_mode = Some("none".to_string());
            }
            Ok(())
        })
        .expect("keyless declaration should save");

        // Explicit replacement: the declaration clears, the credential lands.
        let outcome = edit_credential(&store, &id, Some("MODELS_UNIT_TEST_KEY"), false)
            .expect("edit with an explicit key succeeds");
        assert!(
            outcome.stdout.contains("credential: replaced"),
            "{}",
            outcome.stdout
        );
        let record = UserPrefs::load()
            .model_by_id(&id)
            .expect("model persisted")
            .clone();
        assert_eq!(
            record.auth_mode, None,
            "an explicit key replacement must clear the stale declaration"
        );
        assert!(
            record.credential_ref.is_some() && record.has_secret,
            "the replacement credential must be stored: {:?}",
            record.credential_state
        );

        // Keep-existing edit (no key flags) on this NO-LONGER-declared
        // record: the posture is untouched and the stored credential is
        // carried over unchanged. (The declared-keyless preservation and its
        // no-reference sibling are pinned by the dedicated tests above.)
        let outcome = edit_credential(&store, &id, None, false).expect("keep-existing edit");
        assert!(
            outcome.stdout.contains("credential: unchanged"),
            "{}",
            outcome.stdout
        );
        let record = UserPrefs::load()
            .model_by_id(&id)
            .expect("model persisted")
            .clone();
        assert_eq!(record.auth_mode, None);
        assert!(record.credential_ref.is_some());

        // `--clear-api-key` keeps the GUI Delete posture: the record goes
        // missing (and the declaration, if any, stays a coherent keyless
        // statement about the endpoint).
        let id2 = add_model(
            &store,
            "Keyless2",
            "M",
            "http://127.0.0.1:11/v1",
            Some("MODELS_UNIT_TEST_KEY"),
        );
        UserPrefs::update_transaction(|prefs| {
            if let Some(record) = prefs
                .advanced
                .saved_models
                .iter_mut()
                .find(|model| model.id == id2)
            {
                record.auth_mode = Some("none".to_string());
            }
            Ok(())
        })
        .expect("keyless declaration should save");
        let outcome = edit_credential(&store, &id2, None, true).expect("clear succeeds");
        assert!(
            outcome.stdout.contains("credential: cleared"),
            "{}",
            outcome.stdout
        );
        let record = UserPrefs::load()
            .model_by_id(&id2)
            .expect("model persisted")
            .clone();
        assert_eq!(
            record.credential_state,
            CredentialState::Missing,
            "the clear must mark the record missing (GUI Delete parity)"
        );
        assert_eq!(
            record.auth_mode,
            Some("none".to_string()),
            "clearing the key keeps the endpoint's keyless statement"
        );
    }
}

#[cfg(test)]
mod preflight_hint_tests {
    use super::*;
    use crate::support::ENV_LOCK;
    use crate::support::test_support::TempHome;

    #[test]
    fn preflight_hint_matches_post_quarantine_absence_and_context() {
        let _env_lock = ENV_LOCK.lock().unwrap_or_else(|p| p.into_inner());
        let home = TempHome::new("preflight-hint-quarantined");
        let settings = pinvou3_lib::platform::paths::settings_path();
        std::fs::create_dir_all(settings.parent().unwrap()).unwrap();
        std::fs::write(&settings, "{ bad").unwrap();

        let error = preflight_settings_before_secret_resolution("settings search set")
            .expect_err("corrupt syntax file fails preflight after self-heal quarantine");
        let message = error.to_string();
        assert!(
            message.contains("refusing settings search set"),
            "{message}"
        );
        assert!(
            message.contains("already moved to a quarantine copy"),
            "{message}"
        );
        assert!(
            !message.contains("fix or remove settings.json"),
            "{message}"
        );
        assert!(!home.join("settings.json").exists());
    }
}
