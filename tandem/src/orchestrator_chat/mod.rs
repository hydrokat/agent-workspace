//! The Claude Orchestrator's pane: a chat over the SDK session in [`crate::factory::sdk::chat`].

pub mod app;
pub mod render;

pub use app::ChatApp;

use std::time::Duration;

use crossterm::event::{Event, KeyEventKind};

use crate::factory::sdk::chat::Chat;

/// Runs the pane until the user quits. The caller keeps nothing: dropping the app ends the
/// session.
pub fn run_chat(chat: Chat, title: String) -> Result<(), std::io::Error> {
    let mut app = ChatApp::new(chat, title);

    crossterm::terminal::enable_raw_mode()?;
    let mut stdout = std::io::stdout();
    crossterm::execute!(
        stdout,
        crossterm::terminal::EnterAlternateScreen,
        crossterm::event::EnableMouseCapture,
        crossterm::event::EnableBracketedPaste
    )?;
    let backend = ratatui::backend::CrosstermBackend::new(stdout);
    let mut terminal = ratatui::Terminal::new(backend)?;

    let result = event_loop(&mut app, &mut terminal);

    let _ = crossterm::terminal::disable_raw_mode();
    let _ = crossterm::execute!(
        terminal.backend_mut(),
        crossterm::terminal::LeaveAlternateScreen,
        crossterm::event::DisableMouseCapture,
        crossterm::event::DisableBracketedPaste
    );
    let _ = terminal.show_cursor();
    result
}

fn event_loop<B: ratatui::backend::Backend>(
    app: &mut ChatApp,
    terminal: &mut ratatui::Terminal<B>,
) -> Result<(), std::io::Error> {
    loop {
        app.poll(Duration::from_millis(30));
        if app.take_dirty() {
            terminal.draw(|f| app.render(f.area(), f.buffer_mut()))?;
        }
        while crossterm::event::poll(Duration::from_millis(10))? {
            match crossterm::event::read()? {
                Event::Key(key) if key.kind != KeyEventKind::Release => app.handle_key(&key),
                Event::Mouse(mouse) => app.handle_mouse(&mouse),
                Event::Paste(text) => app.handle_paste(&text),
                Event::Resize(_, _) => app.mark_dirty(),
                _ => {}
            }
        }
        if app.should_quit() {
            return Ok(());
        }
    }
}
