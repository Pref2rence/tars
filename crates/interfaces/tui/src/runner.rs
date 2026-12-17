use crate::app::layout::{conversation_height, transcript_width};
use crate::app::{App, Panel};
use crate::{render, terminal};
use crossterm::event::EventStream;
use futures_util::StreamExt;
use ratatui::DefaultTerminal;
use std::{
    io,
    mem::{Discriminant, discriminant},
    time::{Duration, Instant},
};

// Track only the visible page, never contents such as drafts or credentials.
#[derive(PartialEq, Eq)]
enum Page {
    Panel(Discriminant<Panel>),
    Provider(crate::app::provider::ProviderWizardStep),
    Search(crate::app::WebSearchStep),
    Choice(&'static str),
    Mcp(bool),
}

impl From<&Panel> for Page {
    fn from(panel: &Panel) -> Self {
        match panel {
            Panel::Provider(w) => Self::Provider(w.step),
            Panel::WebSearch(w) => Self::Search(w.step),
            Panel::Choices { menu, .. } => Self::Choice(menu.title()),
            Panel::Mcp(m) => Self::Mcp(m.add_form.is_some()),
            _ => Self::Panel(discriminant(panel)),
        }
    }
}

#[derive(Default)]
struct Motion {
    panel: Option<Page>,
    started: Option<Instant>,
}

impl Motion {
    fn sample(&mut self, panel: Option<&Panel>, now: Instant) -> f32 {
        let next = panel.map(Page::from);
        if self.panel != next {
            self.started = next.as_ref().map(|_| now);
            self.panel = next;
        }
        let Some(start) = self.started else {
            return 1.0;
        };
        const DURATION: Duration = Duration::from_millis(140);
        let t = now.saturating_duration_since(start).as_secs_f32() / DURATION.as_secs_f32();
        if t >= 1.0 {
            self.started = None;
            return 1.0;
        }
        1.0 - (1.0 - t).powi(2)
    }
}

pub(crate) async fn run(app: &mut App, terminal: &mut DefaultTerminal) -> io::Result<()> {
    let mut events = EventStream::new();
    let mut tick = tokio::time::interval(Duration::from_millis(50));
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    // Environment checks begin after terminal initialization; the main
    // screen is only drawn once the splash settles.
    let mut motion = Motion::default();
    let mut animation = tokio::time::interval(Duration::from_millis(16));
    animation.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    app.begin_startup();
    loop {
        let mut redraw = false;
        tokio::select! {
            event = events.next() => match event {
                Some(Ok(event)) => {
                    app.event(event);
                    if let Some(pending) = app.pending_external_edit.take() {
                        let edit_result = match crate::input::editor::resolve_editor_command() {
                            Ok(cmd) => {
                                drop(events);
                                let res = match terminal::run_with_suspended_terminal(
                                    terminal,
                                    || {
                                        crate::input::editor::edit_prompt_with_command(
                                            &cmd,
                                            &pending.initial,
                                        )
                                    },
                                ) {
                                    Ok(res) => res,
                                    Err(io_err) => {
                                        Err(format!("Terminal suspend/resume failed: {io_err}"))
                                    }
                                };
                                events = EventStream::new();
                                res
                            }
                            Err(err) => Err(err),
                        };
                        app.apply_external_edit_result(&pending.key, edit_result);
                        let size = terminal.size()?;
                        app.view_width = transcript_width(size.width);
                        app.view_height = size.height;
                        app.refresh_size_flags();
                        app.viewport_height =
                            conversation_height(size.height, size.width, app);
                        redraw = true;
                    }
                }
                Some(Err(error)) => return Err(error),
                None => return Err(io::Error::new(io::ErrorKind::UnexpectedEof, "terminal input closed")),
            },
            _ = app.drive_next_job(), if app.has_jobs() => {},
            _ = animation.tick(), if motion.started.is_some() => { redraw = true; },
            _ = tick.tick() => {
                let size = terminal.size()?;
                app.view_width = transcript_width(size.width);
                app.view_height = size.height;
                app.refresh_size_flags();
                app.viewport_height = conversation_height(size.height, size.width, app);
                app.poll();
                redraw = app.dirty;
                if app.done { return Ok(()); }
            },
        }
        // Keep streaming/background jobs on the regular polling cadence.
        if redraw || motion.panel != app.panel.as_ref().map(Page::from) {
            let progress = motion.sample(app.panel.as_ref(), Instant::now());
            terminal.draw(|frame| {
                if progress < 1.0 {
                    render::draw_motion(frame, app, progress);
                } else {
                    render::draw(frame, app);
                }
            })?;
            app.dirty = false;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn motion_follows_page_changes_not_selection_or_filter_edits() {
        let start = Instant::now();
        let mut motion = Motion::default();
        let menu = Panel::Commands {
            query: String::new(),
            selected: 0,
        };
        assert_eq!(motion.sample(Some(&menu), start), 0.0);
        let filtered = Panel::Commands {
            query: "mo".into(),
            selected: 1,
        };
        assert_eq!(
            motion.sample(Some(&filtered), start + Duration::from_millis(70)),
            0.75
        );
        assert_eq!(
            motion.sample(Some(&filtered), start + Duration::from_millis(140)),
            1.0
        );
        assert!(motion.started.is_none());
        let models = Panel::Models {
            query: String::new(),
            selected: 0,
        };
        assert_eq!(
            motion.sample(Some(&models), start + Duration::from_millis(150)),
            0.0
        );
        assert_eq!(motion.sample(None, start + Duration::from_millis(160)), 1.0);
        assert!(motion.started.is_none());
    }
}
