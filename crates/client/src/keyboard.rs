use crate::runtime::Command;
use gpui_kit::*;
use serde_json::json;
use std::{cell::RefCell, collections::BTreeSet, rc::Rc};
use tokio::sync::mpsc::UnboundedSender;

const ROWS: &[&[(&str, u16)]] = &[
    &[
        ("Esc", 27),
        ("F1", 112),
        ("F2", 113),
        ("F3", 114),
        ("F4", 115),
        ("F5", 116),
        ("F6", 117),
        ("F7", 118),
        ("F8", 119),
        ("F9", 120),
        ("F10", 121),
        ("F11", 122),
        ("F12", 123),
        ("PrtSc", 44),
        ("ScrLk", 145),
        ("Pause", 19),
    ],
    &[
        ("~", 192),
        ("1", 49),
        ("2", 50),
        ("3", 51),
        ("4", 52),
        ("5", 53),
        ("6", 54),
        ("7", 55),
        ("8", 56),
        ("9", 57),
        ("0", 48),
        ("-", 189),
        ("=", 187),
        ("退格", 8),
        ("Ins", 45),
        ("Home", 36),
        ("PgUp", 33),
    ],
    &[
        ("Tab", 9),
        ("Q", 81),
        ("W", 87),
        ("E", 69),
        ("R", 82),
        ("T", 84),
        ("Y", 89),
        ("U", 85),
        ("I", 73),
        ("O", 79),
        ("P", 80),
        ("[", 219),
        ("]", 221),
        ("\\", 220),
        ("Del", 46),
        ("End", 35),
        ("PgDn", 34),
    ],
    &[
        ("Caps", 20),
        ("A", 65),
        ("S", 83),
        ("D", 68),
        ("F", 70),
        ("G", 71),
        ("H", 72),
        ("J", 74),
        ("K", 75),
        ("L", 76),
        (";", 186),
        ("'", 222),
        ("Enter", 13),
        ("Num", 144),
        ("÷", 111),
        ("×", 106),
        ("−", 109),
    ],
    &[
        ("LShift", 160),
        ("Z", 90),
        ("X", 88),
        ("C", 67),
        ("V", 86),
        ("B", 66),
        ("N", 78),
        ("M", 77),
        (",", 188),
        (".", 190),
        ("/", 191),
        ("RShift", 161),
        ("↑", 38),
        ("N7", 103),
        ("N8", 104),
        ("N9", 105),
        ("+", 107),
    ],
    &[
        ("LCtrl", 162),
        ("LWin", 91),
        ("LAlt", 164),
        ("空格", 32),
        ("RAlt", 165),
        ("RWin", 92),
        ("菜单", 93),
        ("RCtrl", 163),
        ("←", 37),
        ("↓", 40),
        ("→", 39),
        ("N4", 100),
        ("N5", 101),
        ("N6", 102),
    ],
    &[
        ("N1", 97),
        ("N2", 98),
        ("N3", 99),
        ("N0", 96),
        ("N.", 110),
        ("N Enter", 269),
    ],
];
pub fn keyboard(
    tx: UnboundedSender<Command>,
    selected: Rc<RefCell<BTreeSet<u16>>>,
) -> impl IntoElement {
    let mut panel = div().flex().flex_col().gap_1().p_2().bg(rgb(0xe6ebef));
    for keys in ROWS {
        let mut row = div().flex().gap_1();
        for &(label, key) in *keys {
            let tx = tx.clone();
            let mods = selected.clone();
            let active = mods.borrow().contains(&key);
            row = row.child(
                div()
                    .id(("key", key as usize))
                    .px_2()
                    .py_1()
                    .rounded_sm()
                    .cursor_pointer()
                    .bg(rgb(if active { 0x96dfcc } else { 0xffffff }))
                    .text_xs()
                    .child(label)
                    .on_click(move |_, window, _| {
                        let mut mods = mods.borrow_mut();
                        if matches!(key, 91 | 92 | 160..=165) {
                            if !mods.remove(&key) {
                                mods.insert(key);
                            }
                            window.refresh();
                            return;
                        }
                        let send = |vk: u16, down: bool| {
                            let msg = if vk == 269 {
                                json!({"op":"key","vk":13,"extended":true,"down":down})
                            } else {
                                json!({"op":"key","vk":vk,"down":down})
                            };
                            let _ = tx.send(Command::Remote { payload: msg });
                        };
                        for vk in mods.iter() {
                            send(*vk, true);
                        }
                        send(key, true);
                        send(key, false);
                        for vk in mods.iter().rev() {
                            send(*vk, false);
                        }
                        mods.clear();
                        window.refresh();
                    }),
            );
        }
        panel = panel.child(row);
    }
    panel
}
