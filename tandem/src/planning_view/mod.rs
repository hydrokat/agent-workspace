//! Specs, Tasks & Sprints window: browse planning documents and leave review
//! comments for agents to act on in their next pass. Runs in its own tmux window.

pub mod app;
pub mod data;
pub mod delete;
pub mod render;
pub mod texts;

pub use app::PlanningApp;

use std::path::Path;
use std::time::Duration;

use crossterm::event::{Event, KeyEventKind};

use crate::tmux::client::{TmuxClient, socket_for};
use crate::tmux::layout::Layout;

pub fn run_planning(workspace: &Path) -> Result<(), std::io::Error> {
    let mut app = PlanningApp::new(workspace.to_path_buf());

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

    return_to_main(workspace);
    result
}

fn event_loop<B: ratatui::backend::Backend>(
    app: &mut PlanningApp,
    terminal: &mut ratatui::Terminal<B>,
) -> Result<(), std::io::Error> {
    loop {
        if app.take_dirty() {
            terminal.draw(|f| app.render(f.area(), f.buffer_mut()))?;
        }
        if crossterm::event::poll(Duration::from_millis(80))? {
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

fn return_to_main(workspace: &Path) {
    let Ok(pane) = std::env::var("TMUX_PANE") else {
        return;
    };
    let tmux = TmuxClient::new(socket_for(workspace), None);
    let _ = Layout::new(&tmux).close_planning_window(&pane);
}
