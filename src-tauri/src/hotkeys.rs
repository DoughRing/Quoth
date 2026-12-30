use std::fmt;

/// Modifier bits used by the macOS event tap. The values are deliberately
/// independent of CoreGraphics so parsing and tests do not need a window server.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Modifiers(u8);

impl Modifiers {
    pub const CONTROL: Self = Self(1);
    pub const OPTION: Self = Self(2);
    pub const SHIFT: Self = Self(4);
    pub const COMMAND: Self = Self(8);

    pub const fn contains(self, other: Self) -> bool {
        self.0 & other.0 == other.0
    }

    pub const fn is_empty(self) -> bool {
        self.0 == 0
    }

    pub fn insert(&mut self, other: Self) {
        self.0 |= other.0;
    }

    pub const fn bits(self) -> u8 {
        self.0
    }

    pub const fn from_bits(bits: u8) -> Self {
        Self(bits & 0x0f)
    }
}

impl std::ops::BitOr for Modifiers {
    type Output = Self;

    fn bitor(self, rhs: Self) -> Self::Output {
        Self::from_bits(self.0 | rhs.0)
    }
}

impl std::ops::BitOrAssign for Modifiers {
    fn bitor_assign(&mut self, rhs: Self) {
        self.insert(rhs);
    }
}

/// A parsed global shortcut. `key_code` is the ANSI virtual key code used by
/// CGEvent; `key_name` is the stable, human-readable form stored in config.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Hotkey {
    pub key_code: u16,
    pub modifiers: Modifiers,
    pub key_name: String,
}

impl Hotkey {
    pub fn new(key_code: u16, modifiers: Modifiers, key_name: impl Into<String>) -> Self {
        Self {
            key_code,
            modifiers,
            key_name: key_name.into(),
        }
    }

    pub fn speak_default() -> Self {
        Self::new(44, Modifiers::OPTION | Modifiers::SHIFT, "/")
    }

    pub fn pause_default() -> Self {
        Self::new(49, Modifiers::OPTION, "space")
    }

    pub fn dictate_default() -> Self {
        Self::new(39, Modifiers::OPTION | Modifiers::SHIFT, "'")
    }

    pub fn matches(&self, key_code: u16, modifiers: Modifiers) -> bool {
        self.key_code == key_code && self.modifiers == modifiers
    }

    /// Parse forms such as `option+shift+/`, `ctrl+alt+k`, and `⌥⇧'`.
    /// A modifier is required so a plain letter is never stolen globally.
    pub fn parse(input: &str) -> Result<Self, String> {
        let input = input.trim();
        if input.is_empty() {
            return Err("hotkey is empty".into());
        }
        if input.contains(':') {
            return Self::parse_raw(input);
        }

        let (mut modifiers, key_token) = if input.contains('+') {
            let mut modifiers = Modifiers::default();
            let mut key = None;
            for part in input.split('+') {
                let part = part.trim();
                if part.is_empty() {
                    continue;
                }
                if let Some(modifier) = parse_modifier(part) {
                    modifiers.insert(modifier);
                } else if key.replace(part).is_some() {
                    return Err(format!("multiple keys in hotkey: {input}"));
                }
            }
            (
                modifiers,
                key.ok_or_else(|| "hotkey has no key".to_string())?,
            )
        } else {
            let mut modifiers = Modifiers::default();
            let mut rest = input;
            while let Some(first) = rest.chars().next() {
                let modifier = match first {
                    '⌃' => Modifiers::CONTROL,
                    '⌥' => Modifiers::OPTION,
                    '⇧' => Modifiers::SHIFT,
                    '⌘' => Modifiers::COMMAND,
                    _ => break,
                };
                modifiers.insert(modifier);
                rest = &rest[first.len_utf8()..];
            }
            (modifiers, rest)
        };

        if key_token.is_empty() {
            return Err("hotkey has no key".into());
        }
        if modifiers.is_empty() {
            return Err("global hotkeys need at least one modifier".into());
        }

        let (key_code, mut key_name, implicit_shift) = parse_key(key_token)?;
        if implicit_shift {
            modifiers.insert(Modifiers::SHIFT);
        }
        // Keep the canonical spelling independent of the input's capitalization.
        key_name = key_name.to_string();
        Ok(Self::new(key_code, modifiers, key_name))
    }

    /// Parse the encoding used by the existing Swift app: `keyCode:rawModifiers`.
    /// NSEvent modifier flags are persisted there, rather than CGEvent flags.
    pub fn parse_raw(input: &str) -> Result<Self, String> {
        let mut parts = input.split(':');
        let code = parts
            .next()
            .and_then(|part| part.trim().parse::<u16>().ok())
            .ok_or_else(|| format!("invalid raw hotkey key code: {input}"))?;
        let raw = parts
            .next()
            .and_then(|part| part.trim().parse::<u32>().ok())
            .ok_or_else(|| format!("invalid raw hotkey modifiers: {input}"))?;
        if parts.next().is_some() {
            return Err(format!("invalid raw hotkey: {input}"));
        }
        const CONTROL: u32 = 1 << 18;
        const OPTION: u32 = 1 << 19;
        const SHIFT: u32 = 1 << 17;
        const COMMAND: u32 = 1 << 20;
        let mut modifiers = Modifiers::default();
        if raw & CONTROL != 0 {
            modifiers.insert(Modifiers::CONTROL);
        }
        if raw & OPTION != 0 {
            modifiers.insert(Modifiers::OPTION);
        }
        if raw & SHIFT != 0 {
            modifiers.insert(Modifiers::SHIFT);
        }
        if raw & COMMAND != 0 {
            modifiers.insert(Modifiers::COMMAND);
        }
        // Some early Rust configs used the compact low bits for control and
        // option. Accept those without confusing unrelated AppKit flags.
        let supported_mask = CONTROL | OPTION | SHIFT | COMMAND | 0x3;
        if raw & !supported_mask == 0 {
            if raw & 0x1 != 0 {
                modifiers.insert(Modifiers::CONTROL);
            }
            if raw & 0x2 != 0 {
                modifiers.insert(Modifiers::OPTION);
            }
        }
        if modifiers.is_empty() {
            return Err("global hotkeys need at least one modifier".into());
        }
        Ok(Self::new(code, modifiers, key_name_for_code(code)))
    }

    /// The lossless on-disk representation shared with the Swift implementation.
    pub fn to_raw_config_string(&self) -> String {
        const CONTROL: u32 = 1 << 18;
        const OPTION: u32 = 1 << 19;
        const SHIFT: u32 = 1 << 17;
        const COMMAND: u32 = 1 << 20;
        let mut raw = 0;
        if self.modifiers.contains(Modifiers::CONTROL) {
            raw |= CONTROL;
        }
        if self.modifiers.contains(Modifiers::OPTION) {
            raw |= OPTION;
        }
        if self.modifiers.contains(Modifiers::SHIFT) {
            raw |= SHIFT;
        }
        if self.modifiers.contains(Modifiers::COMMAND) {
            raw |= COMMAND;
        }
        format!("{}:{raw}", self.key_code)
    }

    pub fn to_config_string(&self) -> String {
        let mut parts = Vec::new();
        if self.modifiers.contains(Modifiers::CONTROL) {
            parts.push("control");
        }
        if self.modifiers.contains(Modifiers::OPTION) {
            parts.push("option");
        }
        if self.modifiers.contains(Modifiers::SHIFT) {
            parts.push("shift");
        }
        if self.modifiers.contains(Modifiers::COMMAND) {
            parts.push("command");
        }
        parts.push(self.key_name.as_str());
        parts.join("+")
    }
}

impl fmt::Display for Hotkey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.modifiers.contains(Modifiers::CONTROL) {
            write!(f, "⌃")?;
        }
        if self.modifiers.contains(Modifiers::OPTION) {
            write!(f, "⌥")?;
        }
        if self.modifiers.contains(Modifiers::SHIFT) {
            write!(f, "⇧")?;
        }
        if self.modifiers.contains(Modifiers::COMMAND) {
            write!(f, "⌘")?;
        }
        let key = match self.key_name.as_str() {
            "space" => "Space",
            "return" => "Return",
            "escape" => "Esc",
            "delete" => "Delete",
            other => other,
        };
        write!(f, "{key}")
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HotkeyConfig {
    pub speak: Hotkey,
    pub pause: Hotkey,
    pub dictate: Hotkey,
}

impl Default for HotkeyConfig {
    fn default() -> Self {
        Self {
            speak: Hotkey::speak_default(),
            pause: Hotkey::pause_default(),
            dictate: Hotkey::dictate_default(),
        }
    }
}

impl HotkeyConfig {
    pub fn validate(&self) -> Result<(), String> {
        let hotkeys = [&self.speak, &self.pause, &self.dictate];
        for (index, hotkey) in hotkeys.iter().enumerate() {
            if hotkey.modifiers.is_empty() {
                return Err(format!("hotkey {} needs a modifier", index + 1));
            }
            for other in &hotkeys[index + 1..] {
                if hotkey.key_code == other.key_code && hotkey.modifiers == other.modifiers {
                    return Err("speak, pause, and dictate hotkeys must be distinct".into());
                }
            }
        }
        Ok(())
    }
}

fn key_name_for_code(code: u16) -> String {
    let name = match code {
        0 => "a",
        1 => "s",
        2 => "d",
        3 => "f",
        4 => "h",
        5 => "g",
        6 => "z",
        7 => "x",
        8 => "c",
        9 => "v",
        11 => "b",
        12 => "q",
        13 => "w",
        14 => "e",
        15 => "r",
        16 => "y",
        17 => "t",
        18 => "1",
        19 => "2",
        20 => "3",
        21 => "4",
        22 => "6",
        23 => "5",
        24 => "=",
        25 => "9",
        26 => "7",
        27 => "-",
        28 => "8",
        29 => "0",
        30 => "]",
        31 => "o",
        32 => "u",
        33 => "[",
        34 => "i",
        35 => "p",
        37 => "l",
        38 => "j",
        39 => "'",
        40 => "k",
        41 => ";",
        42 => "\\",
        43 => ",",
        44 => "/",
        45 => "n",
        46 => "m",
        47 => ".",
        48 => "tab",
        49 => "space",
        51 => "delete",
        53 => "escape",
        36 => "return",
        76 => "return",
        117 => "forwarddelete",
        123 => "left",
        124 => "right",
        125 => "down",
        126 => "up",
        115 => "home",
        119 => "end",
        116 => "pageup",
        121 => "pagedown",
        _ => return format!("key{code}"),
    };
    name.into()
}

fn parse_modifier(token: &str) -> Option<Modifiers> {
    match token.to_ascii_lowercase().as_str() {
        "ctrl" | "control" | "⌃" => Some(Modifiers::CONTROL),
        "opt" | "option" | "alt" | "⌥" => Some(Modifiers::OPTION),
        "shift" | "⇧" => Some(Modifiers::SHIFT),
        "cmd" | "command" | "⌘" => Some(Modifiers::COMMAND),
        _ => None,
    }
}

fn parse_key(token: &str) -> Result<(u16, String, bool), String> {
    let lower = token.to_ascii_lowercase();
    let named = match lower.as_str() {
        "space" | "spacebar" => Some((49, "space")),
        "return" | "enter" => Some((36, "return")),
        "escape" | "esc" => Some((53, "escape")),
        "tab" => Some((48, "tab")),
        "delete" | "backspace" => Some((51, "delete")),
        "forwarddelete" | "forward-delete" => Some((117, "forwarddelete")),
        "up" | "arrowup" => Some((126, "up")),
        "down" | "arrowdown" => Some((125, "down")),
        "left" | "arrowleft" => Some((123, "left")),
        "right" | "arrowright" => Some((124, "right")),
        "home" => Some((115, "home")),
        "end" => Some((119, "end")),
        "pageup" => Some((116, "pageup")),
        "pagedown" => Some((121, "pagedown")),
        _ => None,
    };
    if let Some((code, name)) = named {
        return Ok((code, name.into(), false));
    }

    let mut chars = token.chars();
    let first = chars.next().ok_or_else(|| "empty key".to_string())?;
    if chars.next().is_none() {
        let (code, name, shift) = match first {
            'a'..='z' => (ansi_letter(first), first.to_string(), false),
            'A'..='Z' => (
                ansi_letter(first.to_ascii_lowercase()),
                first.to_ascii_lowercase().to_string(),
                true,
            ),
            '0'..='9' => (ansi_digit(first), first.to_string(), false),
            '/' | '?' => (44, "/".into(), first == '?'),
            '\'' | '"' => (39, "'".into(), first == '"'),
            '-' | '_' => (27, "-".into(), first == '_'),
            '=' | '+' => (24, "=".into(), first == '+'),
            '[' | '{' => (33, "[".into(), first == '{'),
            ']' | '}' => (30, "]".into(), first == '}'),
            ';' | ':' => (41, ";".into(), first == ':'),
            '\\' | '|' => (42, "\\".into(), first == '|'),
            ',' | '<' => (43, ",".into(), first == '<'),
            '.' | '>' => (47, ".".into(), first == '>'),
            '`' | '~' => (50, "`".into(), first == '~'),
            _ => return Err(format!("unsupported key: {token}")),
        };
        return Ok((code, name, shift));
    }

    if let Some(number) = lower.strip_prefix('f') {
        if let Ok(number) = number.parse::<u16>() {
            let code = match number {
                1 => 122,
                2 => 120,
                3 => 99,
                4 => 118,
                5 => 96,
                6 => 97,
                7 => 98,
                8 => 100,
                9 => 101,
                10 => 109,
                11 => 103,
                12 => 111,
                13 => 107,
                14 => 113,
                15 => 105,
                16 => 106,
                17 => 64,
                18 => 79,
                19 => 80,
                20 => 90,
                _ => return Err(format!("unsupported function key: {token}")),
            };
            return Ok((code, lower, false));
        }
    }
    Err(format!("unsupported key: {token}"))
}

fn ansi_letter(letter: char) -> u16 {
    match letter {
        'a' => 0,
        'b' => 11,
        'c' => 8,
        'd' => 2,
        'e' => 14,
        'f' => 3,
        'g' => 5,
        'h' => 4,
        'i' => 34,
        'j' => 38,
        'k' => 40,
        'l' => 37,
        'm' => 46,
        'n' => 45,
        'o' => 31,
        'p' => 35,
        'q' => 12,
        'r' => 15,
        's' => 1,
        't' => 17,
        'u' => 32,
        'v' => 9,
        'w' => 13,
        'x' => 7,
        'y' => 16,
        'z' => 6,
        _ => unreachable!(),
    }
}

fn ansi_digit(digit: char) -> u16 {
    match digit {
        '0' => 29,
        '1' => 18,
        '2' => 19,
        '3' => 20,
        '4' => 21,
        '5' => 23,
        '6' => 22,
        '7' => 26,
        '8' => 28,
        '9' => 25,
        _ => unreachable!(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn current_defaults_are_safe_and_distinct() {
        let config = HotkeyConfig::default();
        assert_eq!(config.speak.key_code, 44);
        assert_eq!(config.pause.key_code, 49);
        assert_eq!(config.dictate.key_code, 39);
        assert!(config
            .speak
            .matches(44, Modifiers::OPTION | Modifiers::SHIFT));
        config.validate().unwrap();
    }

    #[test]
    fn parses_named_and_symbol_shortcuts() {
        let named = Hotkey::parse("ctrl+alt+k").unwrap();
        assert_eq!(named.key_code, 40);
        assert!(named.modifiers.contains(Modifiers::CONTROL));
        assert!(named.modifiers.contains(Modifiers::OPTION));
        assert_eq!(named.to_config_string(), "control+option+k");

        let symbols = Hotkey::parse("⌥⇧'").unwrap();
        assert_eq!(symbols, Hotkey::dictate_default());
        assert_eq!(symbols.to_string(), "⌥⇧'");
    }

    #[test]
    fn shifted_characters_add_shift() {
        let hotkey = Hotkey::parse("option+?").unwrap();
        assert_eq!(hotkey.key_code, 44);
        assert!(hotkey.modifiers.contains(Modifiers::SHIFT));
        assert_eq!(hotkey.key_name, "/");
    }

    #[test]
    fn rejects_unsafe_or_incomplete_shortcuts() {
        assert!(Hotkey::parse("k").is_err());
        assert!(Hotkey::parse("ctrl+").is_err());
        assert!(Hotkey::parse("ctrl+not-a-key").is_err());
        assert!(Hotkey::parse("ctrl+k+alt+j").is_err());
    }

    #[test]
    fn duplicate_hotkeys_are_rejected() {
        let mut config = HotkeyConfig::default();
        config.pause = config.speak.clone();
        assert!(config.validate().is_err());
    }

    #[test]
    fn raw_swift_encoding_round_trips() {
        let raw = Hotkey::parse("44:655360").unwrap();
        assert_eq!(raw, Hotkey::speak_default());
        assert_eq!(raw.to_raw_config_string(), "44:655360");
        assert_eq!(Hotkey::parse("49:524288").unwrap(), Hotkey::pause_default());
        assert_eq!(Hotkey::parse("44:131074").unwrap(), Hotkey::speak_default());
        assert!(Hotkey::parse("44:0").is_err());
    }
}
