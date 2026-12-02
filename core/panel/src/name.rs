// SPDX-License-Identifier: AGPL-3.0-or-later
//! Local, bounded joystick keyboard. Only Apply produces a host command.
use osrf_mix_label as label;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Editor {
    pub text: [u8; 8],
    pub position: usize,
    // 0..8: character positions, 8..72: alphabet, 72..75: footer.
    pub focus: usize,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Action {
    None,
    Apply,
    Undo,
    Back,
}
impl Editor {
    pub fn new(text: [u8; 8]) -> Self {
        Self {
            text,
            position: 0,
            focus: 0,
        }
    }
    pub fn valid(&self) -> Option<[u8; 8]> {
        let s = core::str::from_utf8(&self.text).ok()?;
        label::check(s).ok().and_then(|s| label::pad(s).ok())
    }
    pub fn input(&mut self, key: u8, editable: bool) -> Action {
        match key {
            6 => return Action::Apply,
            7 => return Action::Back,
            8 => return Action::Undo,
            1 if self.focus < 8 => self.focus = 72 + self.position / 3,
            1 if self.focus < 16 => self.focus -= 8,
            1 if self.focus < 72 => self.focus -= 8,
            1 => self.focus = 64 + self.position,
            2 if self.focus < 64 => self.focus += 8,
            2 if self.focus < 72 => self.focus = 72 + (self.focus - 64) / 3,
            2 => self.focus = self.position,
            3 if self.focus < 8 => self.focus = self.focus.saturating_sub(1),
            4 if self.focus < 8 => self.focus = (self.focus + 1).min(7),
            3 if self.focus < 72 && self.focus % 8 != 0 => self.focus -= 1,
            4 if self.focus < 72 && self.focus % 8 != 7 => self.focus += 1,
            3 if self.focus >= 72 => {
                self.focus = if self.focus == 72 { 74 } else { self.focus - 1 }
            }
            4 if self.focus >= 72 => {
                self.focus = if self.focus == 74 { 72 } else { self.focus + 1 }
            }
            5 if self.focus < 8 => {
                self.position = self.focus;
                self.focus =
                    8 + label::code(self.text[self.position] as char).unwrap_or(0) as usize;
            }
            5 if self.focus < 72 && editable => {
                self.text[self.position] = label::ALPHABET[self.focus - 8];
                self.position = (self.position + 1).min(7);
            }
            5 if self.focus == 72 => return Action::Apply,
            5 if self.focus == 73 => return Action::Undo,
            5 if self.focus == 74 => return Action::Back,
            _ => {}
        }
        if self.focus < 8 {
            self.position = self.focus;
        }
        Action::None
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn vertical_wrap_never_types_or_applies() {
        let mut e = Editor::new(*b"Vocals  ");
        assert_eq!(e.input(1, true), Action::None);
        assert_eq!(e.focus, 72); // first character -> bottom Apply action
        assert_eq!(e.input(2, true), Action::None);
        assert_eq!(e.focus, 0);
        e.focus = 7;
        e.position = 7;
        assert_eq!(e.input(1, true), Action::None);
        assert_eq!(e.focus, 74);
        assert_eq!(e.input(2, true), Action::None);
        assert_eq!(e.focus, 7);
        assert_eq!(e.text, *b"Vocals  ");
    }
}
