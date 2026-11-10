//! The tools offered to the lead, in a fixed order.

use fusor_protocol::ToolSpec;

use crate::Tool;
use crate::bash::Bash;
use crate::edit::Edit;
use crate::glob::Glob;
use crate::grep::Grep;
use crate::read::Read;
use crate::read_stored::ReadStored;
use crate::write::Write;

/// The registered tools. Specs are sent in registration order, which never changes, so the
/// prompt cache prefix stays stable.
pub struct ToolRegistry {
    tools: Vec<Box<dyn Tool>>,
}

impl ToolRegistry {
    /// The M0 tools: Read, Write, Edit, Glob, Grep, Bash and ReadStored.
    pub fn m0_default() -> Self {
        Self {
            tools: vec![
                Box::new(Read),
                Box::new(Write),
                Box::new(Edit),
                Box::new(Glob),
                Box::new(Grep),
                Box::new(Bash),
                Box::new(ReadStored),
            ],
        }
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
