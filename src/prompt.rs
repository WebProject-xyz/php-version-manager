use crate::interaction::{Interaction, TtyInteraction};
use anyhow::Result;

/// Ask a yes/no question. `assume_yes` short-circuits to true; a
/// non-interactive stdin returns `default` so scripts never hang on a
/// hidden prompt. Esc/q counts as "no".
pub fn confirm(prompt: &str, default: bool, assume_yes: bool) -> Result<bool> {
    TtyInteraction.confirm(prompt, default, assume_yes)
}
