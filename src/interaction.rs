use anyhow::{Context, Result};
use dialoguer::{Confirm, Select, theme::ColorfulTheme};
use std::io::IsTerminal;

/// Seam for terminal interaction so production commands talk to a real TTY
/// while in-process tests can drive interactive flows deterministically.
pub trait Interaction {
    /// Whether the current session has an interactive terminal attached.
    fn is_interactive(&self) -> bool;

    /// Raw yes/no prompt, invoked only when interactive and not `assume_yes`.
    /// `Ok(None)` represents cancellation (Esc/q).
    fn prompt_confirm(&mut self, prompt: &str, default: bool) -> Result<Option<bool>>;

    /// Raw single-choice prompt, invoked only when interactive.
    /// `Ok(None)` represents cancellation (Esc/q).
    fn prompt_select(
        &mut self,
        prompt: &str,
        items: &[String],
        default: usize,
    ) -> Result<Option<usize>>;

    /// Ask a yes/no question. `assume_yes` short-circuits to true; a
    /// non-interactive session returns `default` so scripts never hang on a
    /// hidden prompt. Esc/q counts as "no".
    fn confirm(&mut self, prompt: &str, default: bool, assume_yes: bool) -> Result<bool> {
        if assume_yes {
            return Ok(true);
        }
        if !self.is_interactive() {
            return Ok(default);
        }
        Ok(self.prompt_confirm(prompt, default)?.unwrap_or(false))
    }

    /// Present a single-choice list. Returns `Ok(None)` when the user cancels
    /// (Esc/q). Fails if the session is non-interactive.
    fn select(&mut self, prompt: &str, items: &[String], default: usize) -> Result<Option<usize>> {
        if !self.is_interactive() {
            anyhow::bail!("Interactive selection requires a terminal");
        }
        self.prompt_select(prompt, items, default)
    }
}

/// Production adapter backed by `std::io::stdin().is_terminal()` and `dialoguer`.
#[derive(Debug, Default, Clone, Copy)]
pub struct TtyInteraction;

impl Interaction for TtyInteraction {
    fn is_interactive(&self) -> bool {
        std::io::stdin().is_terminal()
    }

    fn prompt_confirm(&mut self, prompt: &str, default: bool) -> Result<Option<bool>> {
        Confirm::with_theme(&ColorfulTheme::default())
            .with_prompt(prompt)
            .default(default)
            .interact_opt()
            .context("Failed to read confirmation from terminal")
    }

    fn prompt_select(
        &mut self,
        prompt: &str,
        items: &[String],
        default: usize,
    ) -> Result<Option<usize>> {
        Select::with_theme(&ColorfulTheme::default())
            .with_prompt(prompt)
            .default(default)
            .items(items)
            .interact_opt()
            .context("Failed to read selection from terminal")
    }
}

#[cfg(test)]
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ScriptedResponse {
    Confirm(Option<bool>),
    Select(Option<usize>),
}

/// Deterministic test adapter that replays scripted answers without touching a TTY.
#[cfg(test)]
#[derive(Debug, Default)]
pub struct ScriptedInteraction {
    interactive: bool,
    responses: std::collections::VecDeque<ScriptedResponse>,
    pub seen_prompts: Vec<String>,
}

#[cfg(test)]
impl ScriptedInteraction {
    pub fn interactive() -> Self {
        Self {
            interactive: true,
            ..Self::default()
        }
    }

    pub fn non_interactive() -> Self {
        Self {
            interactive: false,
            ..Self::default()
        }
    }

    pub fn with_confirm(mut self, answer: bool) -> Self {
        self.responses
            .push_back(ScriptedResponse::Confirm(Some(answer)));
        self
    }

    pub fn with_confirm_cancel(mut self) -> Self {
        self.responses.push_back(ScriptedResponse::Confirm(None));
        self
    }

    pub fn with_select(mut self, choice: Option<usize>) -> Self {
        self.responses.push_back(ScriptedResponse::Select(choice));
        self
    }

    pub fn remaining_responses(&self) -> usize {
        self.responses.len()
    }
}

#[cfg(test)]
impl Interaction for ScriptedInteraction {
    fn is_interactive(&self) -> bool {
        self.interactive
    }

    fn prompt_confirm(&mut self, prompt: &str, _default: bool) -> Result<Option<bool>> {
        self.seen_prompts.push(prompt.to_string());
        match self.responses.pop_front() {
            Some(ScriptedResponse::Confirm(ans)) => Ok(ans),
            Some(other) => anyhow::bail!(
                "Expected Confirm response for prompt '{}', got {:?}",
                prompt,
                other
            ),
            None => anyhow::bail!("No scripted response left for confirm prompt '{}'", prompt),
        }
    }

    fn prompt_select(
        &mut self,
        prompt: &str,
        items: &[String],
        _default: usize,
    ) -> Result<Option<usize>> {
        self.seen_prompts.push(prompt.to_string());
        match self.responses.pop_front() {
            Some(ScriptedResponse::Select(choice)) => {
                if let Some(idx) = choice
                    && idx >= items.len()
                {
                    anyhow::bail!(
                        "Scripted selection index {} out of bounds for {} items",
                        idx,
                        items.len()
                    );
                }
                Ok(choice)
            }
            Some(other) => anyhow::bail!(
                "Expected Select response for prompt '{}', got {:?}",
                prompt,
                other
            ),
            None => anyhow::bail!("No scripted response left for select prompt '{}'", prompt),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scripted_confirm_short_circuits_on_assume_yes() {
        let mut io = ScriptedInteraction::interactive();
        assert!(io.confirm("Proceed?", false, true).unwrap());
        assert!(io.seen_prompts.is_empty());
    }

    #[test]
    fn scripted_confirm_returns_default_when_non_interactive() {
        let mut io = ScriptedInteraction::non_interactive();
        assert!(io.confirm("Proceed?", true, false).unwrap());
        assert!(!io.confirm("Proceed?", false, false).unwrap());
        assert!(io.seen_prompts.is_empty());
    }

    #[test]
    fn scripted_confirm_replays_answers_and_treats_cancel_as_false() {
        let mut io = ScriptedInteraction::interactive()
            .with_confirm(true)
            .with_confirm(false)
            .with_confirm_cancel();

        assert!(io.confirm("First?", false, false).unwrap());
        assert!(!io.confirm("Second?", true, false).unwrap());
        assert!(!io.confirm("Third?", true, false).unwrap());
        assert_eq!(io.remaining_responses(), 0);
        assert_eq!(io.seen_prompts, vec!["First?", "Second?", "Third?"]);
    }

    #[test]
    fn scripted_select_replays_choice_and_cancel() {
        let items = vec!["a".to_string(), "b".to_string()];
        let mut io = ScriptedInteraction::interactive()
            .with_select(Some(1))
            .with_select(None);

        assert_eq!(io.select("Pick", &items, 0).unwrap(), Some(1));
        assert_eq!(io.select("Pick again", &items, 0).unwrap(), None);
        assert_eq!(io.remaining_responses(), 0);
    }

    #[test]
    fn scripted_select_rejects_non_interactive_and_out_of_bounds() {
        let items = vec!["only".to_string()];
        let mut non_tty = ScriptedInteraction::non_interactive();
        assert!(non_tty.select("Pick", &items, 0).is_err());

        let mut oob = ScriptedInteraction::interactive().with_select(Some(5));
        assert!(oob.select("Pick", &items, 0).is_err());
    }
}
