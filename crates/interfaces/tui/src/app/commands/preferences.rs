use super::{App, Panel};

#[derive(Clone, Copy)]
pub(crate) enum ChoiceMenu {
    Settings,
    Theme,
    Notifications,
    Export,
}

impl ChoiceMenu {
    pub(crate) fn command(self) -> &'static str {
        match self {
            Self::Export => "export",
            _ => "settings",
        }
    }
    pub(crate) fn title(self) -> &'static str {
        match self {
            Self::Settings => "Settings",
            Self::Theme => "Settings · Theme",
            Self::Notifications => "Settings · Notifications",
            Self::Export => "Export",
        }
    }
    pub(crate) fn labels(self) -> &'static [&'static str] {
        match self {
            Self::Settings => &["Theme", "Notifications", "Thinking preview"],
            Self::Theme => &["auto", "dark", "light", "high-contrast"],
            Self::Notifications => &["auto", "osc9", "osc777", "bel", "off"],
            Self::Export => &["Markdown conversation", "Recovery materials"],
        }
    }
    pub(crate) fn detail(self, app: &App, i: usize) -> &'static str {
        match self {
            Self::Settings => match i {
                0 => app.theme_mode.as_str(),
                1 => app.notification_mode.as_str(),
                _ => {
                    if app.show_thinking {
                        "on"
                    } else {
                        "off"
                    }
                }
            },
            Self::Export => "",
            _ if self.labels()[i] == self.current(app) => "(current)",
            _ => "",
        }
    }
    fn current(self, app: &App) -> &'static str {
        match self {
            Self::Theme => app.theme_mode.as_str(),
            Self::Notifications => app.notification_mode.as_str(),
            _ => "",
        }
    }
}

impl App {
    pub(super) fn open_choices(&mut self, menu: ChoiceMenu) {
        let selected = menu
            .labels()
            .iter()
            .position(|v| *v == menu.current(self))
            .unwrap_or(0);
        self.panel = Some(Panel::Choices { menu, selected });
    }
    pub(super) fn choose(&mut self, menu: ChoiceMenu, selected: usize) {
        let value = menu.labels()[selected];
        match menu {
            ChoiceMenu::Settings if selected < 2 => {
                self.picker_parents.push(Panel::Choices { menu, selected });
                self.open_choices(if selected == 0 {
                    ChoiceMenu::Theme
                } else {
                    ChoiceMenu::Notifications
                });
            }
            ChoiceMenu::Settings => self.thinking_command(""),
            ChoiceMenu::Theme => self.theme_command(value),
            ChoiceMenu::Notifications => self.notify_command(value),
            ChoiceMenu::Export if selected == 0 => self.export_markdown(""),
            ChoiceMenu::Export => self.export(),
        }
    }
}
