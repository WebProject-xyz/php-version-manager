use crate::commands;
use crate::interaction::{Interaction, TtyInteraction};
use anyhow::Result;
use colored::Colorize;
use std::future::Future;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum MenuAction {
    Use,
    Install,
    Uninstall,
    Prune,
    List,
    ListRemote,
    Current,
    Default,
    Init,
    Exit,
}

#[derive(Debug, Clone, Copy)]
struct MenuItem {
    label: &'static str,
    action: MenuAction,
}

const ROOT_MENU_ITEMS: &[MenuItem] = &[
    MenuItem {
        label: "Use         (Switch active PHP version)",
        action: MenuAction::Use,
    },
    MenuItem {
        label: "Install     (Install a PHP version)",
        action: MenuAction::Install,
    },
    MenuItem {
        label: "Uninstall   (Remove a PHP version)",
        action: MenuAction::Uninstall,
    },
    MenuItem {
        label: "Prune       (Remove superseded patch versions)",
        action: MenuAction::Prune,
    },
    MenuItem {
        label: "List        (View locally installed versions)",
        action: MenuAction::List,
    },
    MenuItem {
        label: "List-Remote (View all available cloud versions)",
        action: MenuAction::ListRemote,
    },
    MenuItem {
        label: "Current     (Print the currently active PHP version)",
        action: MenuAction::Current,
    },
    MenuItem {
        label: "Default     (Set the default PHP version for new shells)",
        action: MenuAction::Default,
    },
    MenuItem {
        label: "Init        (Initialize a .php-version file)",
        action: MenuAction::Init,
    },
    MenuItem {
        label: "Exit",
        action: MenuAction::Exit,
    },
];

async fn execute_action(action: MenuAction) -> Result<()> {
    match action {
        MenuAction::Use => {
            commands::use_cmd::Use {
                version: None,
                silent: false,
                yes: false,
            }
            .call()
            .await
        }
        MenuAction::Install => {
            commands::install::Install {
                version: None,
                packages: vec![],
                yes: false,
            }
            .call()
            .await
        }
        MenuAction::Uninstall => {
            commands::uninstall::Uninstall {
                version: None,
                yes: false,
            }
            .call()
            .await
        }
        MenuAction::Prune => commands::prune::Prune { yes: false }.call().await,
        MenuAction::List => commands::ls::Ls.call().await,
        MenuAction::ListRemote => {
            commands::ls_remote::LsRemote {
                version_prefix: None,
            }
            .call()
            .await
        }
        MenuAction::Current => commands::current::Current {}.call().await,
        MenuAction::Default => {
            commands::default_cmd::DefaultCmd { version: None }
                .call()
                .await
        }
        MenuAction::Init => commands::init::Init {}.call().await,
        MenuAction::Exit => Ok(()),
    }
}

pub async fn run_root_menu() -> Result<()> {
    let mut io = TtyInteraction;
    run_root_menu_with(&mut io, execute_action).await
}

async fn run_root_menu_with<F, Fut>(io: &mut dyn Interaction, mut dispatch: F) -> Result<()>
where
    F: FnMut(MenuAction) -> Fut,
    Fut: Future<Output = Result<()>>,
{
    if !io.is_interactive() {
        anyhow::bail!(
            "Interactive menu requires a terminal. Run 'pvm --help' to see available commands."
        );
    }

    let labels: Vec<String> = ROOT_MENU_ITEMS
        .iter()
        .map(|item| item.label.to_string())
        .collect();

    loop {
        println!();
        let selection = io.select("PVM Interactive Menu", &labels, 0)?;

        let Some(idx) = selection else {
            break; // Esc/Q exits the menu entirely
        };

        let Some(item) = ROOT_MENU_ITEMS.get(idx) else {
            break;
        };

        if item.action == MenuAction::Exit {
            break;
        }

        if let Err(e) = dispatch(item.action).await {
            eprintln!("{} Error: {}", "✗".red(), e);
        }
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::interaction::ScriptedInteraction;

    fn index_of(action: MenuAction) -> usize {
        ROOT_MENU_ITEMS
            .iter()
            .position(|item| item.action == action)
            .expect("action must exist in ROOT_MENU_ITEMS")
    }

    #[tokio::test]
    async fn root_menu_rejects_non_tty() {
        let mut io = ScriptedInteraction::non_interactive();
        let mut dispatched = Vec::new();

        let err = run_root_menu_with(&mut io, |action| {
            dispatched.push(action);
            async { Ok(()) }
        })
        .await
        .unwrap_err();

        assert!(
            err.to_string()
                .contains("Interactive menu requires a terminal"),
            "unexpected error: {}",
            err
        );
        assert!(dispatched.is_empty());
        assert!(io.seen_prompts.is_empty());
    }

    #[tokio::test]
    async fn root_menu_dispatches_selected_actions_until_exit() {
        let mut io = ScriptedInteraction::interactive()
            .with_select(Some(index_of(MenuAction::List)))
            .with_select(Some(index_of(MenuAction::Current)))
            .with_select(Some(index_of(MenuAction::Exit)));
        let mut dispatched = Vec::new();

        run_root_menu_with(&mut io, |action| {
            dispatched.push(action);
            async { Ok(()) }
        })
        .await
        .unwrap();

        assert_eq!(dispatched, vec![MenuAction::List, MenuAction::Current]);
        assert_eq!(io.remaining_responses(), 0);
    }

    #[tokio::test]
    async fn root_menu_exits_cleanly_on_cancel() {
        let mut io = ScriptedInteraction::interactive().with_select(None);
        let mut dispatched = Vec::new();

        run_root_menu_with(&mut io, |action| {
            dispatched.push(action);
            async { Ok(()) }
        })
        .await
        .unwrap();

        assert!(dispatched.is_empty());
        assert_eq!(io.remaining_responses(), 0);
    }

    #[tokio::test]
    async fn root_menu_continues_after_action_error() {
        let mut io = ScriptedInteraction::interactive()
            .with_select(Some(index_of(MenuAction::Uninstall)))
            .with_select(Some(index_of(MenuAction::Prune)))
            .with_select(Some(index_of(MenuAction::Exit)));
        let mut dispatched = Vec::new();

        run_root_menu_with(&mut io, |action| {
            dispatched.push(action);
            async move {
                if action == MenuAction::Uninstall {
                    anyhow::bail!("simulated failure");
                }
                Ok(())
            }
        })
        .await
        .unwrap();

        assert_eq!(dispatched, vec![MenuAction::Uninstall, MenuAction::Prune]);
        assert_eq!(io.remaining_responses(), 0);
    }
}
