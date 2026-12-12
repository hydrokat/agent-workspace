//! Where each part of the Foundry screen goes.

use ratatui::layout::Rect;

/// Below this width the panes are shown one at a time.
pub const WIDE_MIN_COLS: u16 = 110;
pub const STRIP_ROWS: u16 = 1;
pub const FOOTER_ROWS: u16 = 3;
const TAB_ROWS: u16 = 1;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tab {
    Chat,
    Fortress,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Regions {
    pub tabs: Option<Rect>,
    pub chat: Option<Rect>,
    pub canvas: Option<Rect>,
    pub strip: Option<Rect>,
    pub footer: Rect,
}

pub fn is_wide(width: u16) -> bool {
    width >= WIDE_MIN_COLS
}

/// Cuts `rows` off the bottom of `area`, as many as it has.
fn split_bottom(area: Rect, rows: u16) -> (Rect, Rect) {
    let rows = rows.min(area.height);
    let top = Rect::new(area.x, area.y, area.width, area.height - rows);
    let bottom = Rect::new(area.x, top.bottom(), area.width, rows);
    (top, bottom)
}

/// Wide screens give the chat one third and the fortress, strip and footer the
/// rest. Narrow ones show `tab` under a tab bar, above the same footer.
pub fn regions(area: Rect, tab: Tab) -> Regions {
    if is_wide(area.width) {
        let chat = Rect::new(area.x, area.y, area.width / 3, area.height);
        let right = Rect::new(chat.right(), area.y, area.width - chat.width, area.height);
        let (above, footer) = split_bottom(right, FOOTER_ROWS);
        let (canvas, strip) = split_bottom(above, STRIP_ROWS);
        return Regions {
            tabs: None,
            chat: Some(chat),
            canvas: Some(canvas),
            strip: Some(strip),
            footer,
        };
    }
    let tabs = Rect::new(area.x, area.y, area.width, TAB_ROWS.min(area.height));
    let below = Rect::new(area.x, tabs.bottom(), area.width, area.height - tabs.height);
    let (body, footer) = split_bottom(below, FOOTER_ROWS);
    let (chat, canvas, strip) = match tab {
        Tab::Chat => (Some(body), None, None),
        Tab::Fortress => {
            let (canvas, strip) = split_bottom(body, STRIP_ROWS);
            (None, Some(canvas), Some(strip))
        }
    };
    Regions {
        tabs: Some(tabs),
        chat,
        canvas,
        strip,
        footer,
    }
}
