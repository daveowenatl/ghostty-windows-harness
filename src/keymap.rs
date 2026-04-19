//! Virtual-key-code + modifiers → ANSI escape sequence mapping.
//! Follows xterm's convention (the de-facto terminal standard) so that
//! shells and TUIs recognise the sequences.
//!
//! Reference: https://invisible-island.net/xterm/ctlseqs/ctlseqs.html
//! specifically the "PC-Style Function Keys" table.
//!
//! Summary of the families we emit:
//!
//!   Arrows          unmod `\x1b[{A|B|C|D}`        modified `\x1b[1;{m}{A|B|C|D}`
//!   Home/End        unmod `\x1b[H`, `\x1b[F`      modified `\x1b[1;{m}H`, `\x1b[1;{m}F`
//!   Insert/Delete   unmod `\x1b[2~`, `\x1b[3~`    modified `\x1b[2;{m}~`, `\x1b[3;{m}~`
//!   PgUp/PgDn       unmod `\x1b[5~`, `\x1b[6~`    modified `\x1b[5;{m}~`, `\x1b[6;{m}~`
//!   F1..F4          unmod `\x1bO{P|Q|R|S}`        modified `\x1b[1;{m}{P|Q|R|S}`
//!   F5..F12         unmod `\x1b[{n}~`             modified `\x1b[{n};{m}~`
//!                       n = 15, 17, 18, 19, 20, 21, 23, 24  (F5, F6, F7, F8, F9, F10, F11, F12)

use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
    VK_DELETE, VK_DOWN, VK_END, VK_F1, VK_F10, VK_F11, VK_F12, VK_F2, VK_F3, VK_F4, VK_F5, VK_F6,
    VK_F7, VK_F8, VK_F9, VK_HOME, VK_INSERT, VK_LEFT, VK_NEXT, VK_PRIOR, VK_RIGHT, VK_UP,
};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Mods {
    pub shift: bool,
    pub ctrl: bool,
    pub alt: bool,
}

impl Mods {
    /// xterm's modifier encoding: 1 + shift + 2*alt + 4*ctrl.
    /// Returns None when there are no modifiers so callers can emit the
    /// short unmodified form (e.g. "\x1b[A" vs "\x1b[1;2A").
    pub fn xterm_code(self) -> Option<u8> {
        let m = 1 + (self.shift as u8) + 2 * (self.alt as u8) + 4 * (self.ctrl as u8);
        if m == 1 {
            None
        } else {
            Some(m)
        }
    }
}

/// Translate a Win32 virtual-key code + modifier state to bytes to send to
/// the PTY. Returns None for keys that should be left to WM_CHAR (letters,
/// digits, punctuation, Space, Enter, Tab, Backspace, Escape).
pub fn translate(vk: u32, mods: Mods) -> Option<Vec<u8>> {
    // Arrow keys, Home, End, Insert, Delete, PgUp, PgDn, and F-keys. Windows
    // `VK_*` constants are `u16` in windows-sys; cast to u32 for matching.
    match vk {
        // -----------------------------------------------------------------
        // Arrow keys: letter suffix A/B/C/D.
        // -----------------------------------------------------------------
        v if v == VK_UP as u32 => Some(csi_letter(b'A', mods)),
        v if v == VK_DOWN as u32 => Some(csi_letter(b'B', mods)),
        v if v == VK_RIGHT as u32 => Some(csi_letter(b'C', mods)),
        v if v == VK_LEFT as u32 => Some(csi_letter(b'D', mods)),

        // -----------------------------------------------------------------
        // Home and End: same shape as arrows (letter H / F).
        // -----------------------------------------------------------------
        v if v == VK_HOME as u32 => Some(csi_letter(b'H', mods)),
        v if v == VK_END as u32 => Some(csi_letter(b'F', mods)),

        // -----------------------------------------------------------------
        // Tilde family: \x1b[N~ unmodified, \x1b[N;m~ modified.
        // -----------------------------------------------------------------
        v if v == VK_INSERT as u32 => Some(csi_tilde(2, mods)),
        v if v == VK_DELETE as u32 => Some(csi_tilde(3, mods)),
        v if v == VK_PRIOR as u32 => Some(csi_tilde(5, mods)), // Page Up
        v if v == VK_NEXT as u32 => Some(csi_tilde(6, mods)),  // Page Down

        // -----------------------------------------------------------------
        // F1..F4: SS3 form unmodified (\x1bOP..), CSI-1;m form modified.
        // -----------------------------------------------------------------
        v if v == VK_F1 as u32 => Some(f1_f4(b'P', mods)),
        v if v == VK_F2 as u32 => Some(f1_f4(b'Q', mods)),
        v if v == VK_F3 as u32 => Some(f1_f4(b'R', mods)),
        v if v == VK_F4 as u32 => Some(f1_f4(b'S', mods)),

        // -----------------------------------------------------------------
        // F5..F12: tilde family. Numbers are non-contiguous — xterm skips
        // 16 and 22. F11 = 23, F12 = 24.
        // -----------------------------------------------------------------
        v if v == VK_F5 as u32 => Some(csi_tilde(15, mods)),
        v if v == VK_F6 as u32 => Some(csi_tilde(17, mods)),
        v if v == VK_F7 as u32 => Some(csi_tilde(18, mods)),
        v if v == VK_F8 as u32 => Some(csi_tilde(19, mods)),
        v if v == VK_F9 as u32 => Some(csi_tilde(20, mods)),
        v if v == VK_F10 as u32 => Some(csi_tilde(21, mods)),
        v if v == VK_F11 as u32 => Some(csi_tilde(23, mods)),
        v if v == VK_F12 as u32 => Some(csi_tilde(24, mods)),

        // Anything else — letters, digits, punctuation, Space, Enter, Tab,
        // Backspace, Escape, modifier keys themselves — let WM_CHAR handle.
        _ => None,
    }
}

/// Build a CSI sequence that terminates in a letter (`A`..`D`, `H`, `F`, or
/// `P`..`S`). Unmodified form is `\x1b[{letter}`; modified form becomes
/// `\x1b[1;{m}{letter}`.
fn csi_letter(letter: u8, mods: Mods) -> Vec<u8> {
    match mods.xterm_code() {
        None => vec![0x1b, b'[', letter],
        Some(m) => {
            let mut out = Vec::with_capacity(8);
            out.extend_from_slice(b"\x1b[1;");
            push_u8(&mut out, m);
            out.push(letter);
            out
        }
    }
}

/// Build a CSI tilde sequence. Unmodified form is `\x1b[{n}~`; modified form
/// becomes `\x1b[{n};{m}~`.
fn csi_tilde(n: u8, mods: Mods) -> Vec<u8> {
    let mut out = Vec::with_capacity(8);
    out.extend_from_slice(b"\x1b[");
    push_u8(&mut out, n);
    if let Some(m) = mods.xterm_code() {
        out.push(b';');
        push_u8(&mut out, m);
    }
    out.push(b'~');
    out
}

/// F1..F4 dispatch: SS3 form unmodified, CSI `1;m{letter}` when modified.
fn f1_f4(letter: u8, mods: Mods) -> Vec<u8> {
    match mods.xterm_code() {
        None => vec![0x1b, b'O', letter],
        Some(m) => {
            let mut out = Vec::with_capacity(8);
            out.extend_from_slice(b"\x1b[1;");
            push_u8(&mut out, m);
            out.push(letter);
            out
        }
    }
}

/// Append a small decimal number as ASCII digits. Values are always <= 24 (or
/// 1..=8 for the modifier code), so a simple two-digit formatter is enough.
fn push_u8(out: &mut Vec<u8>, n: u8) {
    if n >= 100 {
        out.push(b'0' + (n / 100));
        out.push(b'0' + ((n / 10) % 10));
        out.push(b'0' + (n % 10));
    } else if n >= 10 {
        out.push(b'0' + (n / 10));
        out.push(b'0' + (n % 10));
    } else {
        out.push(b'0' + n);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // ---------------------------------------------------------------------
    // Mods::xterm_code - the encoding table. 1 = none; 2 = shift; 3 = alt;
    // 4 = shift+alt; 5 = ctrl; 6 = ctrl+shift; 7 = ctrl+alt; 8 = all three.
    // ---------------------------------------------------------------------

    #[test]
    fn mod_code_none() {
        assert_eq!(Mods::default().xterm_code(), None);
    }

    #[test]
    fn mod_code_shift() {
        assert_eq!(
            Mods {
                shift: true,
                ..Default::default()
            }
            .xterm_code(),
            Some(2)
        );
    }

    #[test]
    fn mod_code_alt() {
        assert_eq!(
            Mods {
                alt: true,
                ..Default::default()
            }
            .xterm_code(),
            Some(3)
        );
    }

    #[test]
    fn mod_code_shift_alt() {
        assert_eq!(
            Mods {
                shift: true,
                alt: true,
                ..Default::default()
            }
            .xterm_code(),
            Some(4)
        );
    }

    #[test]
    fn mod_code_ctrl() {
        assert_eq!(
            Mods {
                ctrl: true,
                ..Default::default()
            }
            .xterm_code(),
            Some(5)
        );
    }

    #[test]
    fn mod_code_ctrl_shift() {
        assert_eq!(
            Mods {
                ctrl: true,
                shift: true,
                ..Default::default()
            }
            .xterm_code(),
            Some(6)
        );
    }

    #[test]
    fn mod_code_ctrl_alt() {
        assert_eq!(
            Mods {
                ctrl: true,
                alt: true,
                ..Default::default()
            }
            .xterm_code(),
            Some(7)
        );
    }

    #[test]
    fn mod_code_all() {
        assert_eq!(
            Mods {
                shift: true,
                ctrl: true,
                alt: true,
            }
            .xterm_code(),
            Some(8)
        );
    }

    // ---------------------------------------------------------------------
    // Arrows
    // ---------------------------------------------------------------------

    #[test]
    fn arrows_unmodified() {
        assert_eq!(
            translate(VK_UP as u32, Mods::default()).unwrap(),
            b"\x1b[A"
        );
        assert_eq!(
            translate(VK_DOWN as u32, Mods::default()).unwrap(),
            b"\x1b[B"
        );
        assert_eq!(
            translate(VK_RIGHT as u32, Mods::default()).unwrap(),
            b"\x1b[C"
        );
        assert_eq!(
            translate(VK_LEFT as u32, Mods::default()).unwrap(),
            b"\x1b[D"
        );
    }

    #[test]
    fn arrow_with_shift() {
        assert_eq!(
            translate(
                VK_UP as u32,
                Mods {
                    shift: true,
                    ..Default::default()
                }
            )
            .unwrap(),
            b"\x1b[1;2A",
        );
    }

    #[test]
    fn arrow_with_ctrl() {
        assert_eq!(
            translate(
                VK_RIGHT as u32,
                Mods {
                    ctrl: true,
                    ..Default::default()
                }
            )
            .unwrap(),
            b"\x1b[1;5C",
        );
    }

    #[test]
    fn arrow_with_alt() {
        assert_eq!(
            translate(
                VK_LEFT as u32,
                Mods {
                    alt: true,
                    ..Default::default()
                }
            )
            .unwrap(),
            b"\x1b[1;3D",
        );
    }

    #[test]
    fn arrow_with_ctrl_alt_shift() {
        assert_eq!(
            translate(
                VK_UP as u32,
                Mods {
                    shift: true,
                    ctrl: true,
                    alt: true
                }
            )
            .unwrap(),
            b"\x1b[1;8A",
        );
    }

    // Exhaustively exercise every modifier permutation on VK_UP — this is
    // cheap and pins down the whole table.
    #[test]
    fn arrow_all_mod_permutations() {
        let cases: &[(Mods, &[u8])] = &[
            (Mods::default(), b"\x1b[A"),
            (
                Mods {
                    shift: true,
                    ..Default::default()
                },
                b"\x1b[1;2A",
            ),
            (
                Mods {
                    alt: true,
                    ..Default::default()
                },
                b"\x1b[1;3A",
            ),
            (
                Mods {
                    shift: true,
                    alt: true,
                    ..Default::default()
                },
                b"\x1b[1;4A",
            ),
            (
                Mods {
                    ctrl: true,
                    ..Default::default()
                },
                b"\x1b[1;5A",
            ),
            (
                Mods {
                    ctrl: true,
                    shift: true,
                    ..Default::default()
                },
                b"\x1b[1;6A",
            ),
            (
                Mods {
                    ctrl: true,
                    alt: true,
                    ..Default::default()
                },
                b"\x1b[1;7A",
            ),
            (
                Mods {
                    shift: true,
                    ctrl: true,
                    alt: true,
                },
                b"\x1b[1;8A",
            ),
        ];
        for (mods, expected) in cases {
            assert_eq!(
                translate(VK_UP as u32, *mods).unwrap(),
                *expected,
                "VK_UP with {:?}",
                mods
            );
        }
    }

    // ---------------------------------------------------------------------
    // Home and End
    // ---------------------------------------------------------------------

    #[test]
    fn home_end() {
        assert_eq!(
            translate(VK_HOME as u32, Mods::default()).unwrap(),
            b"\x1b[H"
        );
        assert_eq!(
            translate(VK_END as u32, Mods::default()).unwrap(),
            b"\x1b[F"
        );
        assert_eq!(
            translate(
                VK_HOME as u32,
                Mods {
                    ctrl: true,
                    ..Default::default()
                }
            )
            .unwrap(),
            b"\x1b[1;5H"
        );
        assert_eq!(
            translate(
                VK_END as u32,
                Mods {
                    shift: true,
                    ..Default::default()
                }
            )
            .unwrap(),
            b"\x1b[1;2F"
        );
    }

    // ---------------------------------------------------------------------
    // Insert / Delete (tilde family with n=2 and n=3)
    // ---------------------------------------------------------------------

    #[test]
    fn insert_delete() {
        assert_eq!(
            translate(VK_INSERT as u32, Mods::default()).unwrap(),
            b"\x1b[2~"
        );
        assert_eq!(
            translate(VK_DELETE as u32, Mods::default()).unwrap(),
            b"\x1b[3~"
        );
        assert_eq!(
            translate(
                VK_INSERT as u32,
                Mods {
                    shift: true,
                    ..Default::default()
                }
            )
            .unwrap(),
            b"\x1b[2;2~"
        );
        assert_eq!(
            translate(
                VK_DELETE as u32,
                Mods {
                    ctrl: true,
                    alt: true,
                    ..Default::default()
                }
            )
            .unwrap(),
            b"\x1b[3;7~"
        );
    }

    // Exercise every modifier permutation on the tilde form — picks VK_DELETE
    // as a representative.
    #[test]
    fn delete_all_mod_permutations() {
        let cases: &[(Mods, &[u8])] = &[
            (Mods::default(), b"\x1b[3~"),
            (
                Mods {
                    shift: true,
                    ..Default::default()
                },
                b"\x1b[3;2~",
            ),
            (
                Mods {
                    alt: true,
                    ..Default::default()
                },
                b"\x1b[3;3~",
            ),
            (
                Mods {
                    shift: true,
                    alt: true,
                    ..Default::default()
                },
                b"\x1b[3;4~",
            ),
            (
                Mods {
                    ctrl: true,
                    ..Default::default()
                },
                b"\x1b[3;5~",
            ),
            (
                Mods {
                    ctrl: true,
                    shift: true,
                    ..Default::default()
                },
                b"\x1b[3;6~",
            ),
            (
                Mods {
                    ctrl: true,
                    alt: true,
                    ..Default::default()
                },
                b"\x1b[3;7~",
            ),
            (
                Mods {
                    shift: true,
                    ctrl: true,
                    alt: true,
                },
                b"\x1b[3;8~",
            ),
        ];
        for (mods, expected) in cases {
            assert_eq!(
                translate(VK_DELETE as u32, *mods).unwrap(),
                *expected,
                "VK_DELETE with {:?}",
                mods
            );
        }
    }

    // ---------------------------------------------------------------------
    // Page Up / Page Down
    // ---------------------------------------------------------------------

    #[test]
    fn pgup_pgdn() {
        assert_eq!(
            translate(VK_PRIOR as u32, Mods::default()).unwrap(),
            b"\x1b[5~"
        );
        assert_eq!(
            translate(VK_NEXT as u32, Mods::default()).unwrap(),
            b"\x1b[6~"
        );
        assert_eq!(
            translate(
                VK_PRIOR as u32,
                Mods {
                    ctrl: true,
                    ..Default::default()
                }
            )
            .unwrap(),
            b"\x1b[5;5~"
        );
        assert_eq!(
            translate(
                VK_NEXT as u32,
                Mods {
                    ctrl: true,
                    shift: true,
                    ..Default::default()
                }
            )
            .unwrap(),
            b"\x1b[6;6~"
        );
    }

    // ---------------------------------------------------------------------
    // F-keys
    // ---------------------------------------------------------------------

    #[test]
    fn f1_through_f4_unmodified() {
        // SS3 form: \x1bOP Q R S
        assert_eq!(
            translate(VK_F1 as u32, Mods::default()).unwrap(),
            b"\x1bOP"
        );
        assert_eq!(
            translate(VK_F2 as u32, Mods::default()).unwrap(),
            b"\x1bOQ"
        );
        assert_eq!(
            translate(VK_F3 as u32, Mods::default()).unwrap(),
            b"\x1bOR"
        );
        assert_eq!(
            translate(VK_F4 as u32, Mods::default()).unwrap(),
            b"\x1bOS"
        );
    }

    #[test]
    fn f1_with_shift() {
        // Modified form switches to CSI: \x1b[1;2P
        assert_eq!(
            translate(
                VK_F1 as u32,
                Mods {
                    shift: true,
                    ..Default::default()
                }
            )
            .unwrap(),
            b"\x1b[1;2P"
        );
    }

    // Exercise every modifier permutation on VK_F4 (SS3/CSI split).
    #[test]
    fn f4_all_mod_permutations() {
        let cases: &[(Mods, &[u8])] = &[
            (Mods::default(), b"\x1bOS"),
            (
                Mods {
                    shift: true,
                    ..Default::default()
                },
                b"\x1b[1;2S",
            ),
            (
                Mods {
                    alt: true,
                    ..Default::default()
                },
                b"\x1b[1;3S",
            ),
            (
                Mods {
                    shift: true,
                    alt: true,
                    ..Default::default()
                },
                b"\x1b[1;4S",
            ),
            (
                Mods {
                    ctrl: true,
                    ..Default::default()
                },
                b"\x1b[1;5S",
            ),
            (
                Mods {
                    ctrl: true,
                    shift: true,
                    ..Default::default()
                },
                b"\x1b[1;6S",
            ),
            (
                Mods {
                    ctrl: true,
                    alt: true,
                    ..Default::default()
                },
                b"\x1b[1;7S",
            ),
            (
                Mods {
                    shift: true,
                    ctrl: true,
                    alt: true,
                },
                b"\x1b[1;8S",
            ),
        ];
        for (mods, expected) in cases {
            assert_eq!(
                translate(VK_F4 as u32, *mods).unwrap(),
                *expected,
                "VK_F4 with {:?}",
                mods
            );
        }
    }

    #[test]
    fn f5_unmodified() {
        assert_eq!(
            translate(VK_F5 as u32, Mods::default()).unwrap(),
            b"\x1b[15~"
        );
    }

    #[test]
    fn f5_through_f12_unmodified_numbers() {
        // Confirm the unusual numbering: F6=17, F7=18, F8=19, F9=20, F10=21,
        // F11=23 (skipping 22), F12=24.
        assert_eq!(
            translate(VK_F6 as u32, Mods::default()).unwrap(),
            b"\x1b[17~"
        );
        assert_eq!(
            translate(VK_F7 as u32, Mods::default()).unwrap(),
            b"\x1b[18~"
        );
        assert_eq!(
            translate(VK_F8 as u32, Mods::default()).unwrap(),
            b"\x1b[19~"
        );
        assert_eq!(
            translate(VK_F9 as u32, Mods::default()).unwrap(),
            b"\x1b[20~"
        );
        assert_eq!(
            translate(VK_F10 as u32, Mods::default()).unwrap(),
            b"\x1b[21~"
        );
        assert_eq!(
            translate(VK_F11 as u32, Mods::default()).unwrap(),
            b"\x1b[23~"
        );
        assert_eq!(
            translate(VK_F12 as u32, Mods::default()).unwrap(),
            b"\x1b[24~"
        );
    }

    #[test]
    fn f11_is_23_tilde() {
        assert_eq!(
            translate(VK_F11 as u32, Mods::default()).unwrap(),
            b"\x1b[23~"
        );
    }

    #[test]
    fn f5_with_ctrl() {
        assert_eq!(
            translate(
                VK_F5 as u32,
                Mods {
                    ctrl: true,
                    ..Default::default()
                }
            )
            .unwrap(),
            b"\x1b[15;5~"
        );
    }

    #[test]
    fn f12_with_all_mods() {
        assert_eq!(
            translate(
                VK_F12 as u32,
                Mods {
                    shift: true,
                    ctrl: true,
                    alt: true
                }
            )
            .unwrap(),
            b"\x1b[24;8~"
        );
    }

    // ---------------------------------------------------------------------
    // Keys explicitly left to WM_CHAR
    // ---------------------------------------------------------------------

    #[test]
    fn letters_return_none() {
        // A letter like VK_A should be left to WM_CHAR.
        const VK_A: u32 = 0x41;
        const VK_Z: u32 = 0x5A;
        assert_eq!(translate(VK_A, Mods::default()), None);
        assert_eq!(translate(VK_Z, Mods::default()), None);
    }

    #[test]
    fn digits_return_none() {
        // VK_0 .. VK_9 = 0x30 .. 0x39.
        for vk in 0x30u32..=0x39u32 {
            assert_eq!(
                translate(vk, Mods::default()),
                None,
                "digit VK {:#x} should fall through to WM_CHAR",
                vk
            );
        }
    }

    #[test]
    fn space_enter_tab_esc_return_none() {
        const VK_SPACE: u32 = 0x20;
        const VK_RETURN: u32 = 0x0D;
        const VK_TAB: u32 = 0x09;
        const VK_ESCAPE: u32 = 0x1B;
        const VK_BACK: u32 = 0x08;
        assert_eq!(translate(VK_SPACE, Mods::default()), None);
        assert_eq!(translate(VK_RETURN, Mods::default()), None);
        assert_eq!(translate(VK_TAB, Mods::default()), None);
        assert_eq!(translate(VK_ESCAPE, Mods::default()), None);
        assert_eq!(translate(VK_BACK, Mods::default()), None);
    }
}
