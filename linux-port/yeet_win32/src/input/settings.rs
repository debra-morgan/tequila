//! The SCARLETT_* switches of the input code, read once.

use yeet_prompts::prompts::Style;

/// SCARLETT_KEYS_PAD: whether keys and mouse buttons press the pad.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum KeysPad {
    Off,
    /// Not for a while after a real pad was used.
    Auto,
    Always,
}

/// SCARLETT_MOUSE_STICK: what the mouse does where the camera does not take it.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum MouseStick {
    Off,
    On,
    /// The smooth stick on the weapon wheel too.
    Smooth,
}

/// SCARLETT_MAP_MOUSE, `INPUT_PC_MAP_*` of src/input/input_pc.h.
#[derive(Clone, Copy, Debug, PartialEq)]
#[repr(i32)]
pub enum MapMode {
    Off = 0,
    Wheel = 1,
    Full = 2,
}

/// SCARLETT_PROMPTS: what the title's button prompts show.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Prompts {
    /// Key caps after a key or the mouse, the title's Xbox pictures after a pad.
    Auto,
    /// The title's own pictures: nothing is touched.
    Xbox,
    Always(Style),
}

#[derive(Clone, Debug, PartialEq)]
pub struct Settings {
    pub keys_pad: KeysPad,
    /// SCARLETT_MOUSE_SENS (larp LARP_MOUSE_SENS: 1.0, used if over 0.05).
    pub sens: f32,
    /// SCARLETT_MOUSE_INVERT_Y=1: mouse down raises the view.
    pub invert_y: bool,
    /// SCARLETT_MOUSE_CAMERA=off: no mouse look, the mouse moves the right stick instead.
    pub look_off: bool,
    pub mouse_stick: MouseStick,
    pub map: MapMode,
    pub map_drag_sens: f32,
    pub map_drag_invert: bool,
    pub map_wheel_invert: bool,
    /// SCARLETT_CLAIM_PAD=0 turns it off.
    pub claim_pad: bool,
    /// SCARLETT_PAD_HIDES_CURSOR=0 turns it off.
    pub pad_hides_cursor: bool,
    /// SCARLETT_GAMEINPUT=1 asks for the PC GameInput runtime.
    pub runtime: bool,
    /// SCARLETT_INPUT_SCRIPT, a file or the steps.
    pub script: Option<String>,
    pub prompts: Prompts,
}

impl Settings {
    pub fn from_env() -> Self {
        Self::read(|name| std::env::var_os(name).map(|v| v.to_string_lossy().into_owned()))
    }

    pub fn read(var: impl Fn(&str) -> Option<String>) -> Self {
        let is = |name: &str, words: &[&str]| {
            var(name).is_some_and(|v| words.iter().any(|w| v.eq_ignore_ascii_case(w)))
        };
        let on = |name| is(name, &["1", "on", "true"]);
        let number = |name| {
            let value = var(name)?.trim_start().parse::<f32>().ok()?;
            value.is_finite().then_some(value)
        };
        Settings {
            keys_pad: match var("SCARLETT_KEYS_PAD") {
                Some(v) if v == "0" => KeysPad::Off,
                Some(v) if v.eq_ignore_ascii_case("always") => KeysPad::Always,
                _ => KeysPad::Auto,
            },
            sens: number("SCARLETT_MOUSE_SENS").filter(|&s| s > 0.05).unwrap_or(1.0),
            invert_y: on("SCARLETT_MOUSE_INVERT_Y"),
            look_off: is("SCARLETT_MOUSE_CAMERA", &["0", "off", "false", "no", "stick"]),
            mouse_stick: if is("SCARLETT_MOUSE_STICK", &["0", "off"]) {
                MouseStick::Off
            } else if is("SCARLETT_MOUSE_STICK", &["smooth"]) {
                MouseStick::Smooth
            } else {
                MouseStick::On
            },
            map: if is("SCARLETT_MAP_MOUSE", &["0", "off"]) {
                MapMode::Off
            } else if is("SCARLETT_MAP_MOUSE", &["wheel"]) {
                MapMode::Wheel
            } else {
                MapMode::Full
            },
            map_drag_sens: number("SCARLETT_MAP_DRAG_SENS").unwrap_or(2.5).clamp(0.05, 50.0),
            map_drag_invert: on("SCARLETT_MAP_DRAG_INVERT"),
            map_wheel_invert: on("SCARLETT_MAP_WHEEL_INVERT"),
            claim_pad: !is("SCARLETT_CLAIM_PAD", &["0", "off"]),
            pad_hides_cursor: !is("SCARLETT_PAD_HIDES_CURSOR", &["0", "off"]),
            runtime: var("SCARLETT_GAMEINPUT").is_some_and(|v| v.starts_with('1')),
            prompts: if is("SCARLETT_PROMPTS", &["xbox", "pad", "off", "0"]) {
                Prompts::Xbox
            } else if is("SCARLETT_PROMPTS", &["keys", "keycaps", "keyboard"]) {
                Prompts::Always(Style::KeyCaps)
            } else if is("SCARLETT_PROMPTS", &["playstation", "ps"]) {
                Prompts::Always(Style::PlayStation)
            } else if is("SCARLETT_PROMPTS", &["nintendo", "switch"]) {
                Prompts::Always(Style::Nintendo)
            } else {
                Prompts::Auto
            },
            script: var("SCARLETT_INPUT_SCRIPT").filter(|v| !v.is_empty()),
        }
    }
}
