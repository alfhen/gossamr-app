//! Which instance and model a piece of work runs on: the choice, each instance's model list, the Settings defaults, and
//! the resolver that says whether a choice can run now.

use std::collections::HashMap;

use serde::{Deserialize, Deserializer, Serialize};
use serde_json::{Map, Value};

use crate::config::AppConfig;
use crate::connections::{Driver, ProviderInstance};

/// "Default" passes no `--model`, so the login folder's own setting applies.
pub use harness::provider::{valid_model_id, ModelOption, DEFAULT_MODEL, MODEL_ID_LIMIT};
pub const EFFORTS: [&str; 5] = ["low", "medium", "high", "xhigh", "max"];
const CUSTOM_MODEL_LIMIT: usize = 20;

/// Who settles a Claude agent's permission prompts first: Claude Code's auto mode (`auto`, the default) or you, for
/// each step (`ask`). Pip's locked profile never changes with it.
pub use harness::driver::Permissions as AgentPermissions;

/// Reads `agents.permissions` of `config.json`, or of a save: a missing key is Auto, the string `"auto"` is Auto, and
/// any other value asks for each step, the stricter choice. Only a string is read: serde would take `{"auto": null}`
/// for the variant too.
pub fn agent_permissions_of(stored: Option<&Value>) -> AgentPermissions {
    match stored {
        None => AgentPermissions::Auto,
        Some(Value::String(word)) if word == "auto" => AgentPermissions::Auto,
        Some(_) => AgentPermissions::Ask,
    }
}

/// As `agent_permissions_of`, for a key that is there; a value it does not know leaves the other agent settings as
/// they are.
pub fn read_agent_permissions<'de, D: Deserializer<'de>>(deserializer: D) -> Result<AgentPermissions, D::Error> {
    Ok(agent_permissions_of(Some(&Value::deserialize(deserializer)?)))
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ModelChoice {
    pub instance_id: String,
    pub model: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effort: Option<String>,
}

impl ModelChoice {
    /// The model to pass to the program, none for Default.
    pub fn explicit_model(&self) -> Option<String> {
        (self.model != DEFAULT_MODEL).then(|| self.model.clone())
    }
}


#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Use {
    Pip,
    Agents,
}

impl Use {
    /// Every provider of the table runs agents; Pip runs only where the table says.
    fn allowed_on(self, driver: Driver) -> bool {
        self == Self::Agents || driver.runs_pip()
    }
}

fn option(id: &str, label: &str) -> ModelOption {
    ModelOption { id: id.into(), label: label.into() }
}

/// What `codex debug models` last listed for each Codex instance, by instance id. Claude has no such command.
#[derive(Clone, Debug, Default)]
pub struct Found(HashMap<String, Vec<ModelOption>>);

impl Found {
    pub fn new(found: HashMap<String, Vec<ModelOption>>) -> Self {
        Self(found)
    }

    fn has_read(&self, instance_id: &str) -> bool {
        self.0.contains_key(instance_id)
    }
}

/// "Default" passes no `-m` to Codex, so the `config.toml` in the login folder picks the model.
fn built_in(provider: &ProviderInstance, found: &Found) -> Vec<ModelOption> {
    provider.driver.models(found.0.get(&provider.id).map(Vec::as_slice))
}

/// The instance's list: the driver's own (for Codex, what its CLI lists when that was read), then the ids added to it.
/// A hand-edited id that breaks the rule is left out.
pub fn model_list(provider: &ProviderInstance, found: &Found) -> Vec<ModelOption> {
    let mut list = built_in(provider, found);
    for id in provider.config.custom_models.iter().filter(|id| valid_model_id(id)) {
        if !list.iter().any(|m| m.id.eq_ignore_ascii_case(id)) {
            list.push(option(id, id));
        }
    }
    list
}

/// Adds `model` to the instance's list. An id the driver always lists or the instance already has, in any case, changes
/// nothing. What the Codex CLI listed is not counted: that list is not kept, and the added id must outlast it.
pub fn add_custom_model(provider: &mut ProviderInstance, model: &str) -> Result<(), String> {
    if !valid_model_id(model) {
        return Err(format!("A model id uses letters, digits and . _ - [ ], starts with a letter or digit, and is at most {MODEL_ID_LIMIT} characters."));
    }
    if model_list(provider, &Found::default()).iter().any(|m| m.id.eq_ignore_ascii_case(model)) {
        return Ok(());
    }
    if provider.config.custom_models.len() >= CUSTOM_MODEL_LIMIT {
        return Err(format!("Keep it to {CUSTOM_MODEL_LIMIT} added models. Remove one from config.json first."));
    }
    provider.config.custom_models.push(model.into());
    Ok(())
}

/// The Settings defaults. `None` is a default whose instance was removed, which the person has to pick again.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct ModelDefaults {
    pub pip: Option<ModelChoice>,
    pub agents: Option<ModelChoice>,
}

impl Default for ModelDefaults {
    fn default() -> Self {
        let choice = |model: &str, effort: Option<&str>| Some(ModelChoice { instance_id: crate::connections::DEFAULT_CLAUDE.into(), model: model.into(), effort: effort.map(Into::into) });
        Self { pip: choice("sonnet", Some("medium")), agents: choice(DEFAULT_MODEL, None) }
    }
}

impl ModelDefaults {
    pub fn clear_instance(&mut self, instance_id: &str) {
        for slot in [&mut self.pip, &mut self.agents] {
            if slot.as_ref().is_some_and(|c| c.instance_id == instance_id) {
                *slot = None;
            }
        }
    }

    pub fn for_use(&self, use_: Use) -> Option<&ModelChoice> {
        match use_ {
            Use::Pip => self.pip.as_ref(),
            Use::Agents => self.agents.as_ref(),
        }
    }
}

impl ModelDefaults {
    /// Reads the `models` value of `config.json`. A key that is absent keeps its default and a `null` stays cleared.
    /// A key that is there but unreadable is cleared, so the work asks to be picked again instead of running on another
    /// login. The raw value comes back, an object of the unreadable keys or the whole `models` value when that is not an
    /// object, so a save can write it back.
    pub fn from_file(stored: Option<&Value>) -> (Self, Option<Value>) {
        match stored {
            Some(raw) if !raw.is_object() && !raw.is_null() => return (Self { pip: None, agents: None }, Some(raw.clone())),
            _ => {}
        }
        let fallback = Self::default();
        let mut unreadable = Map::new();
        let mut read = |key: &str, fallback: Option<ModelChoice>| match stored.and_then(|s| s.get(key)) {
            None => fallback,
            Some(Value::Null) => None,
            Some(value) => serde_json::from_value(value.clone()).unwrap_or_else(|_| {
                unreadable.insert(key.into(), value.clone());
                None
            }),
        };
        let (pip, agents) = (read("pip", fallback.pip), read("agents", fallback.agents));
        (Self { pip, agents }, (!unreadable.is_empty()).then_some(Value::Object(unreadable)))
    }
}

/// What the page sends to `model_defaults`. Both keys are required (`null` clears one) and nothing is guessed for a
/// key that is missing or malformed, so the person's earlier choice is never swapped for a default they didn't pick.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ModelDefaultsSet {
    #[serde(deserialize_with = "required")]
    pub pip: Option<ModelChoice>,
    #[serde(deserialize_with = "required")]
    pub agents: Option<ModelChoice>,
}

fn required<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Option<ModelChoice>, D::Error> {
    Option::deserialize(deserializer)
}

impl From<ModelDefaultsSet> for ModelDefaults {
    fn from(set: ModelDefaultsSet) -> Self {
        Self { pip: set.pip, agents: set.agents }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Reason {
    Off,
    NotSignedIn,
    NotFound(Driver),
    NoShellSetup,
    Removed,
    CantRun(Driver),
    BadModel,
}

impl Reason {
    /// What Pip or the run says. `name` is the instance's name in Settings.
    pub fn words(self, use_: Use, name: &str) -> String {
        let pip = use_ == Use::Pip;
        match self {
            Self::Off if pip => format!("Pip runs on {name}, which is off. Turn it on in Settings or pick another."),
            Self::Off => format!("Waits for {name}, which is off."),
            Self::NotSignedIn if pip => format!("{name} isn't signed in. Sign in, then ask again."),
            Self::NotSignedIn => format!("Waits until {name} is signed in."),
            Self::NotFound(driver) => format!("`{}` isn't installed.", driver.binary()),
            Self::NoShellSetup => "Gossamr couldn't read your shell setup, so it can't tell which Claude login to use. Check again in Settings.".into(),
            Self::Removed if pip => "Pick which Claude Pip runs on.".into(),
            Self::Removed => format!("{name} was removed. Pick another."),
            Self::CantRun(_) if pip => "Pip runs on Claude only.".into(),
            Self::CantRun(_) => format!("Agents can't run on {name} yet."),
            Self::BadModel if pip => "Pick a model for Pip.".into(),
            Self::BadModel => "Pick a model for this run.".into(),
        }
    }
}

/// The roles of agent-pr-pipeline's wave workflow, by their agent names, in about the order a wave reaches them.
pub const WAVE_ROLES: [&str; 21] = [
    "goals-preflight", "triager", "evals-writer", "implementer", "tester", "verifier", "reviewer", "qa", "arch-reviewer", "product-reviewer", "fixer",
    "docs-writer", "docs-reviewer", "pr-opener", "bot-waiter", "bot-answerer", "land-fixer", "merge-safety", "pipeline-io", "evaluator", "feedback-redactor",
];

/// A wave role as Settings shows it. `choice` is `None` for the wave's own login; `problem` says why the role couldn't run
/// where it is set now.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct WaveRole {
    pub role: String,
    pub choice: Option<ModelChoice>,
    pub problem: Option<String>,
}

/// What the page sends to `wave_roles`: one role, and its choice or `null` for the wave's own login.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct WaveRoleSet {
    pub role: String,
    #[serde(deserialize_with = "required")]
    pub choice: Option<ModelChoice>,
}

/// A role's choice is an agent's, with an effort from the fixed list, which an agent's run doesn't take yet.
pub fn check_role_choice(config: &AppConfig, choice: &ModelChoice, found: &Found) -> Result<ProviderInstance, Reason> {
    let provider = check_choice(config, Use::Agents, &ModelChoice { effort: None, ..choice.clone() }, found)?;
    match choice.effort.as_deref() {
        Some(effort) if !EFFORTS.contains(&effort) => Err(Reason::BadModel),
        _ => Ok(provider),
    }
}

/// Every wave role, with where it runs and why it couldn't run there now. A login that is off counts, as it does for a run.
pub fn wave_roles(config: &AppConfig, found: &Found, standing: impl Fn(&ProviderInstance) -> Standing) -> Vec<WaveRole> {
    let row = |role: &str| {
        let (choice, problem) = match config.wave_role(role) {
            None => (None, None),
            Some(Err(())) => (None, Some("Gossamr can't read this role's choice in config.json. Pick again.".to_string())),
            Some(Ok(choice)) => {
                let reason = match check_role_choice(config, &choice, found) {
                    Err(reason) => Some(reason),
                    Ok(_) => match resolve(config, Use::Agents, Some(&ModelChoice { effort: None, ..choice.clone() }), found, &standing) {
                        Resolution::Unavailable(reason) => Some(reason),
                        Resolution::Ready { .. } => None,
                    },
                };
                let name = config.providers.iter().find(|p| p.id == choice.instance_id).map_or("That instance", |p| p.display_name.as_str());
                let words = reason.map(|reason| match reason {
                    Reason::BadModel => "Pick a model for this role.".to_string(),
                    reason => reason.words(Use::Agents, name),
                });
                (Some(choice), words)
            }
        };
        WaveRole { role: role.into(), choice, problem }
    };
    WAVE_ROLES.iter().map(|role| row(role)).collect()
}

/// A role of a wave that runs away from the wave's own login: its role, its login and its choice.
#[derive(Clone, Debug)]
pub struct RoleOn {
    pub role: &'static str,
    pub on: ProviderInstance,
    pub choice: ModelChoice,
}

/// The roles a wave on `own` runs elsewhere, for its `--roles-on` file. A role whose login is off runs on the wave's own,
/// as a run waits for none that is off. The error names the first role that can't run, and why. A role on another
/// provider must name a model: the pipeline names Claude's, which go with a role on the wave's own provider only.
pub fn roles_on(config: &AppConfig, found: &Found, standing: impl Fn(&ProviderInstance) -> Standing, own: Driver) -> Result<Vec<RoleOn>, String> {
    let mut out = vec![];
    for role in WAVE_ROLES {
        let choice = match config.wave_role(role) {
            None => continue,
            Some(Err(())) => return Err(format!("Gossamr can't read the choice for the role {role}. Pick again in Settings > Wave roles.")),
            Some(Ok(choice)) => choice,
        };
        let name = config.providers.iter().find(|p| p.id == choice.instance_id).map_or("That instance", |p| p.display_name.as_str());
        let reason = match check_role_choice(config, &choice, found) {
            Err(reason) => Some(reason),
            Ok(_) => match resolve(config, Use::Agents, Some(&ModelChoice { effort: None, ..choice.clone() }), found, &standing) {
                Resolution::Unavailable(reason) => Some(reason),
                Resolution::Ready { .. } => None,
            },
        };
        let words = match reason {
            Some(Reason::Off) => continue,
            Some(Reason::BadModel) => Some("pick a model for it".to_owned()),
            Some(reason) => Some(reason.words(Use::Agents, name).trim_end_matches('.').to_owned()),
            None => None,
        };
        if let Some(words) = words {
            return Err(format!("The role {role} can't run: {words}. Change it in Settings > Wave roles."));
        }
        let on = config.providers.iter().find(|p| p.id == choice.instance_id).cloned().ok_or("an instance went")?;
        if on.driver != own && choice.explicit_model().is_none() {
            return Err(format!("The role {role} runs on {name}, which needs a model picked for it: the pipeline names Claude's models only. Pick one in Settings > Wave roles."));
        }
        out.push(RoleOn { role, on, choice });
    }
    Ok(out)
}

/// What the probes and the shell capture know about an instance. The resolver asks; it never spawns anything.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Standing {
    pub shell_readable: bool,
    pub binary_found: bool,
    pub signed_in: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Resolution {
    /// `model` is `None` for "Default", which passes no `--model`.
    Ready { instance_id: String, model: Option<String>, effort: Option<String> },
    Unavailable(Reason),
}

/// Whether a saved choice may name `model`. Nothing is read from a Codex CLI after a restart until a picker asks, so
/// until then any well-formed id passes and the CLI says if it does not know the model.
fn accepts(provider: &ProviderInstance, model: &str, found: &Found) -> bool {
    let unread_codex = provider.driver.lists_models() && !found.has_read(&provider.id);
    model_list(provider, found).iter().any(|m| m.id == model) || (unread_codex && valid_model_id(model))
}

/// Whether `choice` names a model the instance lists and, for Pip only, an effort from the fixed list, for a use its driver runs.
pub fn check_choice(config: &AppConfig, use_: Use, choice: &ModelChoice, found: &Found) -> Result<ProviderInstance, Reason> {
    let provider = config.providers.iter().find(|p| p.id == choice.instance_id).ok_or(Reason::Removed)?;
    if !use_.allowed_on(provider.driver) {
        return Err(Reason::CantRun(provider.driver));
    }
    let listed = accepts(provider, &choice.model, found);
    let allowed_here = use_ == Use::Agents || choice.model != DEFAULT_MODEL;
    let effort_ok = choice.effort.as_deref().is_none_or(|e| use_ == Use::Pip && EFFORTS.contains(&e));
    if listed && allowed_here && effort_ok {
        Ok(provider.clone())
    } else {
        Err(Reason::BadModel)
    }
}

/// `choice`, else the Settings default for `use_`. There is no fallback to another instance.
pub fn resolve(config: &AppConfig, use_: Use, choice: Option<&ModelChoice>, found: &Found, standing: impl Fn(&ProviderInstance) -> Standing) -> Resolution {
    let Some(choice) = choice.or_else(|| config.models.for_use(use_)) else { return Resolution::Unavailable(Reason::Removed) };
    let provider = match check_choice(config, use_, choice, found) {
        Ok(provider) => provider,
        Err(reason) => return Resolution::Unavailable(reason),
    };
    let blocked = if !provider.enabled {
        Some(Reason::Off)
    } else {
        let standing = standing(&provider);
        if !standing.shell_readable {
            Some(Reason::NoShellSetup)
        } else if !standing.binary_found {
            Some(Reason::NotFound(provider.driver))
        } else if !standing.signed_in {
            Some(Reason::NotSignedIn)
        } else {
            None
        }
    };
    match blocked {
        Some(reason) => Resolution::Unavailable(reason),
        None => Resolution::Ready { instance_id: provider.id, model: (choice.model != DEFAULT_MODEL).then(|| choice.model.clone()), effort: choice.effort.clone() },
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::connections::{default_claude, ProviderConfig};

    const READY: Standing = Standing { shell_readable: true, binary_found: true, signed_in: true };

    #[test]
    fn the_mocks_wave_roles_are_the_ones_settings_shows() {
        let mock: Vec<String> = serde_json::from_str(include_str!("../../src/backend/waveRoles.json")).unwrap();
        assert_eq!(mock, WAVE_ROLES, "src/backend/waveRoles.json");
    }

    fn config() -> AppConfig {
        let personal = ProviderInstance { id: "claude_2".into(), display_name: "Claude personal".into(), config: ProviderConfig { custom_models: vec!["claude-opus-5-5[1m]".into()], ..Default::default() }, ..default_claude() };
        let mut config = AppConfig::default();
        config.providers.extend([default_claude(), personal]);
        config
    }

    fn pick(instance: &str, model: &str) -> ModelChoice {
        ModelChoice { instance_id: instance.into(), model: model.into(), effort: None }
    }

    fn resolve_with(config: &AppConfig, use_: Use, choice: &ModelChoice, standing: Standing) -> Resolution {
        resolve(config, use_, Some(choice), &Found::default(), |_| standing)
    }

    fn reason(config: &AppConfig, use_: Use, choice: &ModelChoice, standing: Standing) -> Reason {
        match resolve_with(config, use_, choice, standing) {
            Resolution::Unavailable(reason) => reason,
            ready => panic!("expected a reason, got {ready:?}"),
        }
    }

    #[test]
    fn the_claude_list_is_default_fable_opus_sonnet_haiku_then_the_instances_own_models() {
        let config = config();
        let ids = |at: usize| model_list(&config.providers[at], &Found::default()).into_iter().map(|m| m.id).collect::<Vec<_>>();
        assert_eq!(ids(0), ["default", "claude-fable-5-1", "opus", "sonnet", "haiku"]);
        assert_eq!(ids(1), ["default", "claude-fable-5-1", "opus", "sonnet", "haiku", "claude-opus-5-5[1m]"]);
        assert_eq!(model_list(&config.providers[0], &Found::default())[1].label, "Fable");
    }

    fn codex(id: &str, custom: &[&str]) -> ProviderInstance {
        ProviderInstance { id: id.into(), driver: Driver::Codex, display_name: "Codex".into(), config: ProviderConfig { custom_models: custom.iter().map(|m| m.to_string()).collect(), ..Default::default() }, ..default_claude() }
    }

    fn ids(list: Vec<ModelOption>) -> Vec<String> {
        list.into_iter().map(|m| m.id).collect()
    }

    #[test]
    fn a_codex_list_is_default_then_the_built_in_models_when_nothing_was_read_from_the_cli() {
        let list = ids(model_list(&codex("codex", &["gpt-next"]), &Found::default()));
        assert_eq!(list, ["default", "gpt-6.1-sol", "gpt-6-sol", "gpt-6-luna", "gpt-5.5", "gpt-next"]);
    }

    #[test]
    fn what_the_cli_listed_replaces_the_built_in_models_for_that_instance_only() {
        let found = Found::new(HashMap::from([("codex".to_string(), vec![option("gpt-7", "GPT-7"), option("gpt-6-luna", "GPT-6-Luna")])]));
        assert_eq!(ids(model_list(&codex("codex", &["GPT-7", "mine"]), &found)), ["default", "gpt-7", "gpt-6-luna", "mine"]);
        assert_eq!(ids(model_list(&codex("codex_2", &[]), &found)).len(), 5);
    }

    #[test]
    fn a_model_the_cli_listed_is_still_saved_when_added_and_claude_ignores_what_codex_found() {
        let found = Found::new(HashMap::from([("codex".to_string(), vec![option("gpt-7", "GPT-7")]), ("claude".to_string(), vec![option("gpt-7", "GPT-7")])]));
        let mut provider = codex("codex", &[]);
        add_custom_model(&mut provider, "GPT-7").unwrap();
        assert_eq!(provider.config.custom_models, ["GPT-7"]);
        assert_eq!(ids(model_list(&provider, &found)), ["default", "gpt-7"]);
        assert_eq!(ids(model_list(&provider, &Found::default())), ["default", "gpt-6.1-sol", "gpt-6-sol", "gpt-6-luna", "gpt-5.5", "GPT-7"]);
        assert_eq!(ids(model_list(&default_claude(), &found)), ["default", "claude-fable-5-1", "opus", "sonnet", "haiku"]);
    }

    #[test]
    fn a_saved_codex_model_holds_until_the_cli_list_is_read_and_only_then_must_be_on_it() {
        let provider = codex("codex", &["mine"]);
        let read = Found::new(HashMap::from([("codex".to_string(), vec![option("gpt-6-luna", "x")])]));
        let other = Found::new(HashMap::from([("codex_2".to_string(), vec![option("gpt-6-luna", "x")])]));
        for found in [&Found::default(), &other] {
            assert!(accepts(&provider, "gpt-7", found));
            assert!(!accepts(&provider, "--oops", found));
        }
        assert!(accepts(&provider, "gpt-6-luna", &read) && accepts(&provider, "mine", &read));
        assert!(!accepts(&provider, "gpt-7", &read));
        assert!(!accepts(&default_claude(), "gpt-7", &Found::default()));
    }

    #[test]
    fn every_provider_runs_agents_and_only_claude_runs_pip() {
        for driver in Driver::ALL {
            assert!(Use::Agents.allowed_on(driver), "{driver:?}");
            assert_eq!(Use::Pip.allowed_on(driver), driver == Driver::Claude, "{driver:?}");
        }
    }

    #[test]
    fn a_model_id_starts_with_a_letter_or_digit_uses_a_short_alphabet_and_stops_at_100_characters() {
        for good in ["opus", "claude-opus-5-5[1m]", "gpt-5.1_mini", "4o", &"a".repeat(100)] {
            assert!(valid_model_id(good), "{good}");
        }
        for bad in ["", "-x", "--dangerously-skip-permissions", ".hidden", "[1m]", "two words", "a;b", "a$(id)", "a\nb", "é", &"a".repeat(101)] {
            assert!(!valid_model_id(bad), "{bad:?}");
        }
    }

    #[test]
    fn adding_a_model_keeps_it_on_the_instance_and_adding_it_twice_changes_nothing() {
        let mut config = config();
        add_custom_model(&mut config.providers[0], "claude-sonnet-5-0").unwrap();
        add_custom_model(&mut config.providers[0], "claude-sonnet-5-0").unwrap();
        add_custom_model(&mut config.providers[0], "OPUS").unwrap();
        assert_eq!(config.providers[0].config.custom_models, ["claude-sonnet-5-0"]);
        assert_eq!(config.providers[1].config.custom_models, ["claude-opus-5-5[1m]"]);
        assert!(add_custom_model(&mut config.providers[0], "--model").is_err());
        assert!(add_custom_model(&mut config.providers[0], "x y").is_err());
    }

    #[test]
    fn the_list_of_added_models_has_a_limit() {
        let mut provider = default_claude();
        for n in 0..CUSTOM_MODEL_LIMIT {
            add_custom_model(&mut provider, &format!("m{n}")).unwrap();
        }
        assert!(add_custom_model(&mut provider, "one-more").is_err());
    }

    #[test]
    fn a_hand_edited_model_that_breaks_the_id_rule_is_not_in_the_list() {
        let mut provider = default_claude();
        provider.config.custom_models = vec!["--dangerously-skip-permissions".into(), "fine-1".into(), "a b".into()];
        let ids: Vec<_> = model_list(&provider, &Found::default()).into_iter().map(|m| m.id).collect();
        assert_eq!(&ids[5..], ["fine-1"]);
    }

    #[test]
    fn a_choice_on_a_working_instance_is_ready_and_default_passes_no_model() {
        let config = config();
        let with_effort = ModelChoice { effort: Some("high".into()), ..pick("claude_2", "claude-opus-5-5[1m]") };
        assert_eq!(resolve_with(&config, Use::Pip, &with_effort, READY), Resolution::Ready { instance_id: "claude_2".into(), model: Some("claude-opus-5-5[1m]".into()), effort: Some("high".into()) });
        assert_eq!(resolve_with(&config, Use::Agents, &pick("claude", "default"), READY), Resolution::Ready { instance_id: "claude".into(), model: None, effort: None });
    }

    #[test]
    fn a_choice_that_names_no_instance_is_removed_and_says_which_to_pick() {
        let config = config();
        assert_eq!(reason(&config, Use::Pip, &pick("claude_9", "sonnet"), READY), Reason::Removed);
        assert_eq!(Reason::Removed.words(Use::Pip, "Claude personal"), "Pick which Claude Pip runs on.");
        assert_eq!(Reason::Removed.words(Use::Agents, "Claude personal"), "Claude personal was removed. Pick another.");
    }


    #[test]
    fn a_second_claude_instance_that_is_on_and_signed_in_is_accepted_for_agents() {
        let config = config();
        assert_eq!(resolve_with(&config, Use::Agents, &pick("claude_2", "default"), READY), Resolution::Ready { instance_id: "claude_2".into(), model: None, effort: None });
    }

    #[test]
    fn a_driver_that_cannot_run_the_use_is_cant_run() {
        let mut config = config();
        config.providers.push(ProviderInstance { id: "codex".into(), driver: Driver::Codex, ..default_claude() });
        assert_eq!(reason(&config, Use::Pip, &pick("codex", "gpt-5"), READY), Reason::CantRun(Driver::Codex));
        assert_eq!(Reason::CantRun(Driver::Codex).words(Use::Pip, "Codex"), "Pip runs on Claude only.");
        assert_eq!(Reason::CantRun(Driver::Codex).words(Use::Agents, "Codex"), "Agents can't run on Codex yet.");
    }

    #[test]
    fn an_instance_that_is_off_is_off_before_anything_else_about_it_is_asked() {
        let mut config = config();
        config.providers[1].enabled = false;
        let asked = std::cell::Cell::new(0);
        let choice = pick("claude_2", "sonnet");
        let resolution = resolve(&config, Use::Pip, Some(&choice), &Found::default(), |_| {
            asked.set(asked.get() + 1);
            Standing { shell_readable: false, binary_found: false, signed_in: false }
        });
        assert_eq!((resolution, asked.get()), (Resolution::Unavailable(Reason::Off), 0));
        assert_eq!(Reason::Off.words(Use::Pip, "Claude personal"), "Pip runs on Claude personal, which is off. Turn it on in Settings or pick another.");
        assert_eq!(Reason::Off.words(Use::Agents, "Claude personal"), "Waits for Claude personal, which is off.");
    }

    #[test]
    fn an_unreadable_shell_setup_is_named_before_a_missing_binary_or_a_sign_in() {
        let config = config();
        let standing = Standing { shell_readable: false, binary_found: false, signed_in: false };
        assert_eq!(reason(&config, Use::Pip, &pick("claude", "sonnet"), standing), Reason::NoShellSetup);
        assert!(Reason::NoShellSetup.words(Use::Agents, "Claude").starts_with("Gossamr couldn't read your shell setup"));
    }

    #[test]
    fn a_missing_binary_is_not_found_and_names_the_binary() {
        let standing = Standing { binary_found: false, signed_in: false, ..READY };
        let reason = reason(&config(), Use::Agents, &pick("claude", "default"), standing);
        assert_eq!(reason, Reason::NotFound(Driver::Claude));
        assert_eq!(reason.words(Use::Agents, "Claude"), "`claude` isn't installed.");
    }

    #[test]
    fn a_signed_out_instance_is_not_signed_in_and_never_falls_back_to_another() {
        let config = config();
        let standing = |p: &ProviderInstance| Standing { signed_in: p.id == "claude", ..READY };
        let choice = pick("claude_2", "sonnet");
        assert_eq!(resolve(&config, Use::Pip, Some(&choice), &Found::default(), standing), Resolution::Unavailable(Reason::NotSignedIn));
        assert_eq!(Reason::NotSignedIn.words(Use::Pip, "Claude personal"), "Claude personal isn't signed in. Sign in, then ask again.");
        assert_eq!(Reason::NotSignedIn.words(Use::Agents, "Claude personal"), "Waits until Claude personal is signed in.");
    }

    #[test]
    fn a_model_the_instance_does_not_list_is_a_bad_model() {
        let config = config();
        assert_eq!(reason(&config, Use::Pip, &pick("claude", "claude-opus-5-5[1m]"), READY), Reason::BadModel);
        assert_eq!(reason(&config, Use::Agents, &pick("claude", "gpt-5"), READY), Reason::BadModel);
        assert_eq!(Reason::BadModel.words(Use::Pip, "Claude"), "Pick a model for Pip.");
        assert_eq!(Reason::BadModel.words(Use::Agents, "Claude"), "Pick a model for this run.");
    }

    #[test]
    fn default_is_a_bad_model_for_pip_and_fine_for_agents() {
        let config = config();
        assert_eq!(reason(&config, Use::Pip, &pick("claude", "default"), READY), Reason::BadModel);
        assert!(matches!(resolve_with(&config, Use::Agents, &pick("claude", "default"), READY), Resolution::Ready { .. }));
    }

    #[test]
    fn an_effort_outside_the_fixed_list_is_a_bad_model() {
        let config = config();
        for effort in ["", "MEDIUM", "medium --dangerously-skip-permissions", "extreme"] {
            let choice = ModelChoice { effort: Some(effort.into()), ..pick("claude", "sonnet") };
            assert_eq!(reason(&config, Use::Pip, &choice, READY), Reason::BadModel, "{effort:?}");
        }
        for effort in EFFORTS {
            let choice = ModelChoice { effort: Some(effort.into()), ..pick("claude", "sonnet") };
            assert!(matches!(resolve_with(&config, Use::Pip, &choice, READY), Resolution::Ready { .. }), "{effort}");
        }
    }

    #[test]
    fn agents_take_no_effort() {
        let choice = ModelChoice { effort: Some("high".into()), ..pick("claude", "opus") };
        assert_eq!(reason(&config(), Use::Agents, &choice, READY), Reason::BadModel);
    }

    #[test]
    fn a_hostile_model_string_never_resolves() {
        let config = config();
        for hostile in ["--dangerously-skip-permissions", "sonnet --allowedTools Bash", "sonnet\n--model x", "sonnet; rm -rf ~", "$(id)", "Sonnet", " sonnet", "sonnet\0", "../../etc/passwd", &"a".repeat(5000)] {
            for use_ in [Use::Pip, Use::Agents] {
                assert_eq!(reason(&config, use_, &pick("claude", hostile), READY), Reason::BadModel, "{hostile:?}");
            }
        }
    }

    #[test]
    fn a_hostile_model_hand_edited_into_the_instances_list_is_still_not_accepted() {
        let mut config = config();
        config.providers[0].config.custom_models.push("--dangerously-skip-permissions".into());
        assert_eq!(reason(&config, Use::Agents, &pick("claude", "--dangerously-skip-permissions"), READY), Reason::BadModel);
    }

    #[test]
    fn no_choice_resolves_to_the_settings_default_and_a_cleared_default_is_removed() {
        let mut config = config();
        assert_eq!(resolve(&config, Use::Pip, None, &Found::default(), |_| READY), Resolution::Ready { instance_id: "claude".into(), model: Some("sonnet".into()), effort: Some("medium".into()) });
        assert_eq!(resolve(&config, Use::Agents, None, &Found::default(), |_| READY), Resolution::Ready { instance_id: "claude".into(), model: None, effort: None });
        config.models.clear_instance("claude");
        assert_eq!(resolve(&config, Use::Pip, None, &Found::default(), |_| READY), Resolution::Unavailable(Reason::Removed));
    }

    #[test]
    fn the_defaults_are_sonnet_at_medium_for_pip_and_default_for_agents_both_on_claude() {
        let defaults = ModelDefaults::default();
        assert_eq!(serde_json::to_value(&defaults).unwrap(), serde_json::json!({ "pip": { "instanceId": "claude", "model": "sonnet", "effort": "medium" }, "agents": { "instanceId": "claude", "model": "default" } }));
    }

    #[test]
    fn defaults_read_back_as_written_and_an_unreadable_half_is_cleared_and_kept_aside() {
        let read = |json: &str| ModelDefaults::from_file(Some(&serde_json::from_str(json).unwrap()));
        let mine = ModelDefaults { pip: Some(pick("claude_2", "opus")), agents: None };
        assert_eq!(read(&serde_json::to_string(&mine).unwrap()), (mine, None));
        let (half, kept) = read(r#"{"pip":{"instanceId":"claude_2","model":{"id":"opus","ctx":"1m"}},"agents":{"instanceId":"claude_2","model":"haiku"}}"#);
        assert_eq!((half.pip, half.agents), (None, Some(pick("claude_2", "haiku"))));
        assert_eq!(kept.unwrap().as_object().unwrap().keys().collect::<Vec<_>>(), ["pip"]);
        assert_eq!(read("{}").0, ModelDefaults::default());
        assert_eq!(ModelDefaults::from_file(None).0, ModelDefaults::default());
        for raw in ["5", r#"[{"use":"pip","instanceId":"claude_2"}]"#, r#""claude_2""#, "true"] {
            let (defaults, kept) = read(raw);
            assert_eq!((defaults.pip, defaults.agents, kept), (None, None, Some(serde_json::from_str(raw).unwrap())), "{raw}");
        }
        assert_eq!(read("null").0, ModelDefaults::default());
    }

    #[test]
    fn a_default_that_is_unreadable_is_never_resolved_onto_another_login() {
        let mut config = config();
        config.models = ModelDefaults::from_file(Some(&serde_json::json!({ "pip": { "instanceId": "claude_2", "model": 5 } }))).0;
        assert_eq!(resolve(&config, Use::Pip, None, &Found::default(), |_| READY), Resolution::Unavailable(Reason::Removed));
    }

    #[test]
    fn what_the_page_sets_needs_both_keys_and_readable_choices() {
        let parse = |json: &str| serde_json::from_str::<ModelDefaultsSet>(json);
        let ok = parse(r#"{"pip":{"instanceId":"claude_2","model":"opus","effort":"high"},"agents":null}"#).unwrap();
        assert_eq!(ModelDefaults::from(ok), ModelDefaults { pip: Some(ModelChoice { effort: Some("high".into()), ..pick("claude_2", "opus") }), agents: None });
        for bad in [
            r#"{"agents":{"instanceId":"claude","model":"default"}}"#,
            r#"{"pip":{"instanceId":"claude_2","model":"opus"}}"#,
            r#"{"pip":{"instanceId":"claude_2","model":"opus","effort":3},"agents":null}"#,
            r#"{"pip":{"instanceId":"claude_2"},"agents":null}"#,
            r#"{"pip":null,"agents":null,"extra":1}"#,
            "{}",
            "5",
        ] {
            assert!(parse(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn a_waves_roles_on_leave_out_a_role_whose_login_is_off_and_refuse_one_that_cant_run_or_names_no_model_away_from_claude() {
        let mut config = config();
        config.providers.push(codex("codex", &["gpt-7"]));
        let set = |config: &mut AppConfig, role: &str, choice: ModelChoice| config.set_wave_role(role, Some(&choice)).unwrap();
        set(&mut config, "reviewer", pick("codex", "gpt-7"));
        set(&mut config, "tester", pick("claude_2", "default"));
        let on = roles_on(&config, &Found::default(), |_| READY, Driver::Claude).unwrap();
        let rows: Vec<_> = on.iter().map(|r| (r.role, r.on.id.as_str(), r.choice.model.as_str())).collect();
        assert_eq!(rows, [("tester", "claude_2", "default"), ("reviewer", "codex", "gpt-7")], "in the pipeline's order, and Default is the login's own on Claude");

        config.providers.iter_mut().find(|p| p.id == "codex").unwrap().enabled = false;
        let on = roles_on(&config, &Found::default(), |_| READY, Driver::Claude).unwrap();
        assert_eq!(on.iter().map(|r| r.role).collect::<Vec<_>>(), ["tester"], "a role on a login that is off runs on the wave's own");

        config.providers.iter_mut().find(|p| p.id == "codex").unwrap().enabled = true;
        let signed_out = roles_on(&config, &Found::default(), |p| Standing { signed_in: p.id != "codex", ..READY }, Driver::Claude).unwrap_err();
        assert_eq!(signed_out, "The role reviewer can't run: Waits until Codex is signed in. Change it in Settings > Wave roles.");
        set(&mut config, "reviewer", pick("codex", "default"));
        let no_model = roles_on(&config, &Found::default(), |_| READY, Driver::Claude).unwrap_err();
        assert!(no_model.starts_with("The role reviewer runs on Codex, which needs a model picked for it"), "{no_model}");
        set(&mut config, "reviewer", pick("gone", "gpt-7"));
        assert!(roles_on(&config, &Found::default(), |_| READY, Driver::Claude).unwrap_err().contains("The role reviewer can't run: That instance was removed"));
    }

    #[test]
    fn removing_an_instance_clears_only_the_defaults_that_named_it() {
        let mut config = config();
        config.models = ModelDefaults { pip: Some(pick("claude_2", "opus")), agents: Some(pick("claude", "default")) };
        assert!(crate::connections::remove_provider(&mut config, "claude_2"));
        assert_eq!((config.models.pip, config.models.agents), (None, Some(pick("claude", "default"))));
    }
}
