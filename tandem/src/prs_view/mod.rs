//! Pull Requests window: repository tabs, an Open/Closed filter, and a list of
//! pull requests that open in the browser. Runs in its own tmux window.

pub mod app;
pub mod format;
pub mod render;

pub use app::PrsApp;

use std::path::Path;
use std::time::Duration;

use crossterm::event::{Event, KeyEventKind};

use crate::tmux::client::{TmuxClient, socket_for};
use crate::tmux::layout::Layout;

pub fn run_prs(workspace: &Path) -> Result<(), std::io::Error> {
    let mut app = PrsApp::new(workspace.to_path_buf(), crate::prs::default_runner());

    crossterm::terminal::enable_raw_mode()?;
    let mut stdout = std::io::stdout();
    crossterm::execute!(
        stdout,
        crossterm::terminal::EnterAlternateScreen,
        crossterm::event::EnableMouseCapture
    )?;
    let backend = ratatui::backend::CrosstermBackend::new(stdout);
    let mut terminal = ratatui::Terminal::new(backend)?;

    let result = event_loop(&mut app, &mut terminal);

    let _ = crossterm::terminal::disable_raw_mode();
    let _ = crossterm::execute!(
        terminal.backend_mut(),
        crossterm::terminal::LeaveAlternateScreen,
        crossterm::event::DisableMouseCapture
    );
    let _ = terminal.show_cursor();

    return_to_main(workspace);
    result
}

fn event_loop<B: ratatui::backend::Backend>(
    app: &mut PrsApp,
    terminal: &mut ratatui::Terminal<B>,
) -> Result<(), std::io::Error> {
    loop {
        app.poll();
        if app.take_dirty() {
            terminal.draw(|f| app.render(f.area(), f.buffer_mut()))?;
        }
        if crossterm::event::poll(Duration::from_millis(80))? {
            match crossterm::event::read()? {
                Event::Key(key) if key.kind != KeyEventKind::Release => app.handle_key(&key),
                Event::Mouse(mouse) => app.handle_mouse(&mouse),
                Event::Resize(_, _) => app.render_pending(),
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
    let _ = Layout::new(&tmux).close_prs_window(&pane);
}
