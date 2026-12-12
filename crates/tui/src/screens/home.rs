//! Home (`1`), where the console opens (decision K1). Until its dashboard tiles arrive (K5) it
//! lists the sections and their keys.

use termite::Node;

use super::ScreenId;
use crate::nav::Section;

pub fn view() -> Node {
    let base = ScreenId::Home.key_base();
    let mut rows = vec![Node::label(base + 1, "Sections")];
    rows.extend(Section::ALL.iter().zip(1_u64..).map(|(section, number)| {
        Node::label(
            base + 1 + number,
            format!("  {number}  {}", section.title()),
        )
    }));
    Node::column(base, rows)
}
