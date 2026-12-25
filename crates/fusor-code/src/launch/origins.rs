//! The subset of role sources shown at the start of an interactive chat.

use super::*;
use fusor_config::Setting;

/// Use the winning file, which may be below an unusable project choice.
/// A session pick and a default already name a resolved model.
fn requested<'a>(
    source: &'a ModelSource,
    flag: Option<&'a str>,
    mut files: impl Iterator<Item = Setting<'a, &'a str>>,
) -> (&'a ModelSource, Option<&'a str>) {
    let name = match source {
        ModelSource::File(scope, path) => files
            .find(|s| s.scope == *scope && s.file == path)
            .map(|s| s.value),
        ModelSource::Flag("--model" | "--sidekick-model" | "--critic-model") => flag,
        _ => None,
    };
    (source, name)
}

fn alias_variable(name: &str) -> Option<&'static str> {
    let name = crate::carry::model_alias(name)?;
    fusor_config::MODEL_ALIASES
        .into_iter()
        .find_map(|(alias, var)| (alias == name).then_some(var))
}

pub(super) fn labels(
    launch: &Process,
    settings: &MergedSettings,
    args: &RunArgs,
    models: &crate::headless::Models,
    critic: &critic::Choice,
    scanner: &Scanner,
) -> [String; 3] {
    [
        requested(
            &models.lead_source,
            args.model.as_deref(),
            settings.model_choices(AgentRole::Lead),
        ),
        requested(
            &models.sidekick_source,
            args.sidekick_model.as_deref(),
            settings.model_choices(AgentRole::Sidekick),
        ),
        requested(
            &critic.source,
            args.critic.critic_model.as_deref(),
            settings.critic_choices(),
        ),
    ]
    .map(|(source, name)| {
        let mut label = match source {
            ModelSource::Flag(flag) => *flag,
            ModelSource::File(Scope::Flag, _) => "--settings",
            _ => source.folder().unwrap_or_default(),
        }
        .to_owned();
        // A personal modelAliases entry outranks the shell in ModelChoices::named.
        if let Some(var) = name.and_then(alias_variable)
            && settings.user_env(var).is_none()
            && launch.env.get(var).is_some_and(|v| !v.is_empty())
        {
            if !label.is_empty() {
                label.push_str("  ");
            }
            label.push_str(var);
        }
        safe_line(&label, scanner)
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::launch::tests::Fixture;
    use clap::Parser;
    use fusor_config::load_settings;
    use std::fs;

    #[test]
    fn show_only_the_winning_flags_project_files_and_environment_overrides() {
        let fixture = Fixture::new();
        let mut launch = fixture.process();
        let project = launch.paths.project_root.join(".fusor");
        fs::create_dir_all(&project).unwrap();
        fs::create_dir_all(&launch.paths.fusor_dir).unwrap();
        fs::write(
            project.join("settings.json"),
            r#"{"sidekick":{"model":"none"},"critic":{"model":"fable"}}"#,
        )
        .unwrap();
        fs::write(
            launch.paths.fusor_dir.join("settings.json"),
            r#"{"lead":{"model":"opus"},"modelAliases":{"fable":"claude-sonnet-5-5"}}"#,
        )
        .unwrap();
        launch.env.insert(
            "ANTHROPIC_DEFAULT_FABLE_MODEL".into(),
            "claude-other".into(),
        );
        launch.env.insert(
            "ANTHROPIC_DEFAULT_OPUS_MODEL".into(),
            "claude-haiku-5-5".into(),
        );
        let (settings, _) = load_settings(&launch.paths, &launch.fs, TrustState::Trusted, None);
        let scanner = Scanner::empty();
        let mut args = crate::Cli::parse_from(["fusor"]).run;
        let mut models = ModelChoices {
            session_sidekick: None,
            flags: (None, None),
            settings: &settings,
            available: &[ProviderId::Anthropic].into(),
            env: &launch.env,
            resuming: false,
        }
        .choose_models(true, Some(&|_| Ok(())), &mut Skipped::default())
        .unwrap();
        let file = settings.critic_choices().next().unwrap();
        let mut critic = critic::Choice {
            source: ModelSource::File(file.scope, file.file.into()),
            controls: args.critic.controls(&settings),
            automatic: false,
            selected: None,
        };
        let shown = |args: &RunArgs, models: &crate::headless::Models, critic: &critic::Choice| {
            labels(&launch, &settings, args, models, critic, &scanner)
        };
        assert_eq!(
            shown(&args, &models, &critic),
            [
                "ANTHROPIC_DEFAULT_OPUS_MODEL",
                ".fusor/settings.json",
                ".fusor/settings.json"
            ]
        );

        args.model = Some("anthropic:best[1M]".into());
        models.lead_source = ModelSource::Flag("--model");
        models.sidekick_source = ModelSource::Flag("--no-delegate");
        critic.source = ModelSource::Default;
        assert_eq!(
            shown(&args, &models, &critic),
            ["--model  ANTHROPIC_DEFAULT_OPUS_MODEL", "--no-delegate", ""]
        );

        args.model = Some("claude-haiku-5-5".into());
        models.sidekick_source = ModelSource::Session;
        critic.source = ModelSource::File(Scope::Managed, "managed.json".into());
        assert_eq!(shown(&args, &models, &critic), ["--model", "", ""]);

        models.lead_source = ModelSource::File(Scope::Flag, launch.paths.cwd.join("override.json"));
        assert_eq!(shown(&args, &models, &critic)[0], "--settings");
        assert_eq!(
            model_label(None, &models.lead_source, &launch.paths).1,
            "--settings override.json"
        );
        scanner.learn("FLAG_TOKEN", "--settings");
        assert_eq!(shown(&args, &models, &critic)[0], "[redacted: FLAG_TOKEN]");
    }
}
