use crate::app::App;
use crate::app::layout::{conversation_height, transcript_width};
use crate::{render, terminal};
use crossterm::event::EventStream;
use futures_util::StreamExt;
use ratatui::DefaultTerminal;
use std::{io, time::Duration};

pub(crate) async fn run(app: &mut App, terminal: &mut DefaultTerminal) -> io::Result<()> {
    let mut events = EventStream::new();
    let mut tick = tokio::time::interval(Duration::from_millis(50));
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    // Environment checks begin after terminal initialization; the main
    // screen is only drawn once the splash settles.
    app.begin_startup();
    loop {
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
                        terminal.draw(|frame| render::draw(frame, app))?;
                        app.dirty = false;
                    }
                }
                Some(Err(error)) => return Err(error),
                None => return Err(io::Error::new(io::ErrorKind::UnexpectedEof, "terminal input closed")),
            },
            _ = app.drive_next_job(), if app.has_jobs() => {},
            _ = tick.tick() => {
                let size = terminal.size()?;
                app.view_width = transcript_width(size.width);
                app.view_height = size.height;
                app.refresh_size_flags();
                app.viewport_height = conversation_height(size.height, size.width, app);
                app.poll();
                if app.done { return Ok(()); }
                if app.dirty {
                    terminal.draw(|frame| render::draw(frame, app))?;
                    app.dirty = false;
                }
            },
        }
    }
}
