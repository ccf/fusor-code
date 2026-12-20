//! The tools offered to the lead, in a fixed order.

use fusor_protocol::{ModelRef, ProviderId, ToolSpec};

use std::sync::Arc;

use crate::apply_patch::ApplyPatch;
use crate::bash::Bash;
use crate::edit::Edit;
use crate::glob::Glob;
use crate::grep::Grep;
use crate::read::Read;
use crate::read_stored::ReadStored;
use crate::write::Write;
use crate::{EvidenceBook, Tool};

/// The registered tools. Specs are sent in registration order, which never changes, so the
/// prompt cache prefix stays stable.
pub struct ToolRegistry {
    pub(crate) evidence: Option<Arc<EvidenceBook>>,
    tools: Vec<Box<dyn Tool>>,
}

impl ToolRegistry {
    /// The M0 tools: Read, Write, Edit, Glob, Grep, Bash and ReadStored.
    pub fn m0_default() -> Self {
        Self {
            evidence: None,
            tools: vec![
                Box::new(Read),
                Box::new(Write),
                Box::new(Edit),
                Box::new(Glob),
                Box::new(Grep),
                Box::new(Bash::default()),
                Box::new(ReadStored),
            ],
        }
    }

    /// A live scout. Only these tools and the supervisor's Report are exposed.
    pub fn scout(book: Arc<EvidenceBook>) -> Self {
        Self::scout_with_git_reads(book, Vec::new())
    }

    /// Matching commands also require the internal GitObjectRead permission.
    /// This adds no tool to the scout's schema.
    pub fn scout_with_git_reads(
        book: Arc<EvidenceBook>,
        git_object_reads: Vec<fusor_policy::Rule>,
    ) -> Self {
        Self {
            evidence: Some(book),
            tools: vec![
                Box::new(Read),
                Box::new(Glob),
                Box::new(Grep),
                Box::new(Bash { git_object_reads }),
                Box::new(ReadStored),
            ],
        }
    }

    /// The sidekick's base tools: M0's seven, in M0's order. The supervisor appends `Report`
    /// with [`ToolRegistry::with`].
    pub fn sidekick_default() -> Self {
        Self::m0_default()
    }

    /// The sidekick's base tools for `model`. OpenAI models, direct or through OpenRouter,
    /// are trained on `apply_patch`, so they get it in place of Write and Edit; every other
    /// model gets [`ToolRegistry::sidekick_default`].
    pub fn sidekick_for(model: &ModelRef) -> Self {
        let openai = match model.provider {
            ProviderId::OpenAi => true,
            ProviderId::OpenRouter => model.model.starts_with("openai/"),
            _ => false,
        };
        if !openai {
            return Self::sidekick_default();
        }
        Self {
            evidence: None,
            tools: vec![
                Box::new(Read),
                Box::new(ApplyPatch),
                Box::new(Glob),
                Box::new(Grep),
                Box::new(Bash::default()),
                Box::new(ReadStored),
            ],
        }
    }

    /// `self` with `tool` appended. Tools are offered in the order they were added, which
    /// stays fixed for the registry's life.
    ///
    /// # Panics
    ///
    /// If the registry already has a tool of the same name, which [`ToolRegistry::get`]
    /// would shadow: a programming error.
    pub fn with(mut self, tool: Box<dyn Tool>) -> Self {
        assert!(
            self.get(tool.name()).is_none(),
            "the registry already has a tool named {}",
            tool.name()
        );
        self.tools.push(tool);
        self
    }

    /// Every tool's spec, in registration order.
    pub fn specs(&self) -> Vec<ToolSpec> {
        self.tools.iter().map(|t| t.spec()).collect()
    }

    /// The tool named `name`.
    pub fn get(&self, name: &str) -> Option<&dyn Tool> {
        self.tools
            .iter()
            .find(|t| t.name() == name)
            .map(|t| t.as_ref())
    }
}
