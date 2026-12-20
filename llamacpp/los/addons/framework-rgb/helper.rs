// los-rgb-helper: the framework-rgb addon's privileged write path (issue #5).
//
// The los daemon runs as the user; writing the Framework keyboard LEDs needs
// root (framework_tool --rgbkbd refuses without it -- "Must be root to get
// SMBIOS data", then "Not a Framework Laptop" as the fallback). The old design
// was a root daemon polling the router on its own; this is the replacement:
// one tiny root-owned binary that does ONE write and exits. The daemon spawns
// it through `sudo -n` with the colors on stdin; a sudoers NOPASSWD rule pins
// the command with no arguments (installed by llamacpp/los/setup.sh):
//
//   <user> ALL=(root) NOPASSWD: /usr/local/bin/los-rgb-helper
//
// The rule is exact on purpose: no argument wildcard, so root can only ever
// run this binary with no arguments, and the only input is the color list on
// stdin. The binary is installed root-owned (the user's own ~/.local/bin is
// NOT covered: a NOPASSWD rule on a user-writable path would hand root to
// anything running as the user). See addons/README.md "Privileges".
//
// Protocol: stdin is one or more whitespace-separated 0xRRGGBB tokens (the
// addon sends one line). Every token is validated before anything is exec'd;
// one bad token refuses the whole frame -- a half-written ring is worse than
// none. Then: framework_tool --rgbkbd 0 <colors...>, the exit status passed
// through. No polling, no network, no config, no disk writes.

use std::io::Read;
use std::process::{Command, exit};

/// Where framework_tool lives, in probe order. sudo resets the environment,
/// so the old FRAMEWORK_TOOL knob cannot ride along; the two usual install
/// spots cover the Arch package and a hand-built one.
const TOOL_CANDIDATES: [&str; 2] = ["/usr/bin/framework_tool", "/usr/local/bin/framework_tool"];

/// The ring is 8 LEDs; LED_COUNT may ask for more. The cap is generous and
/// only bounds what a stdin flood can make root exec.
const MAX_COLORS: usize = 256;

/// Validate one token: 0x followed by exactly six hex digits. Returns the
/// token uppercased (framework_tool accepts either; one shape in the journal).
fn valid_color(token: &str) -> Option<String> {
    let hex = token
        .strip_prefix("0x")
        .or_else(|| token.strip_prefix("0X"))?;
    if hex.len() != 6 || !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    Some(format!("0x{}", hex.to_ascii_uppercase()))
}

/// The validated color list for one frame, or the reason to refuse it.
fn parse_colors(input: &str) -> Result<Vec<String>, String> {
    let tokens: Vec<&str> = input.split_whitespace().collect();
    if tokens.is_empty() {
        return Err("no colors on stdin".into());
    }
    if tokens.len() > MAX_COLORS {
        return Err(format!(
            "{} colors: over the cap of {MAX_COLORS}",
            tokens.len()
        ));
    }
    let mut colors = Vec::with_capacity(tokens.len());
    for token in tokens {
        match valid_color(token) {
            Some(c) => colors.push(c),
            None => return Err(format!("not a 0xRRGGBB color: {token:?}")),
        }
    }
    Ok(colors)
}

fn main() {
    let mut input = String::new();
    if let Err(e) = std::io::stdin().read_to_string(&mut input) {
        eprintln!("los-rgb-helper: could not read stdin: {e}");
        exit(1);
    }
    let colors = match parse_colors(&input) {
        Ok(c) => c,
        Err(e) => {
            eprintln!("los-rgb-helper: refusing the frame: {e}");
            exit(1);
        }
    };
    let Some(tool) = TOOL_CANDIDATES
        .iter()
        .find(|p| std::path::Path::new(p).exists())
        .copied()
    else {
        eprintln!(
            "los-rgb-helper: framework_tool not found (looked in {})",
            TOOL_CANDIDATES.join(", ")
        );
        exit(1);
    };
    // --rgbkbd <START> <RGB>...: start at LED 0, one color per LED, the same
    // call the old root daemon made.
    match Command::new(tool)
        .arg("--rgbkbd")
        .arg("0")
        .args(&colors)
        .status()
    {
        Ok(status) if status.success() => exit(0),
        Ok(status) => exit(status.code().unwrap_or(1)),
        Err(e) => {
            eprintln!("los-rgb-helper: could not run {tool}: {e}");
            exit(1);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn accepts_well_formed_colors_only() {
        assert_eq!(valid_color("0xFF0000").as_deref(), Some("0xFF0000"));
        assert_eq!(valid_color("0xff0000").as_deref(), Some("0xFF0000"));
        assert_eq!(valid_color("0X00ab12").as_deref(), Some("0x00AB12"));
        // Five digits, seven digits, no prefix, non-hex: all refused.
        assert!(valid_color("0xFFF00").is_none());
        assert!(valid_color("0xFFF0000").is_none());
        assert!(valid_color("FF0000").is_none());
        assert!(valid_color("0xGG0000").is_none());
        assert!(valid_color("").is_none());
        // Whitespace inside a token: not a color (the split already removed
        // the separators, but a stray one must not slip through).
        assert!(valid_color("0xFF 000").is_none());
    }

    #[test]
    fn parses_a_frame_of_colors() {
        let colors = parse_colors("0xFF0000 0x00ff00\n0x0000ff").unwrap();
        assert_eq!(colors, vec!["0xFF0000", "0x00FF00", "0x0000FF"]);
    }

    #[test]
    fn refuses_empty_over_cap_and_bad_frames() {
        assert!(parse_colors("").is_err());
        assert!(parse_colors("   \n ").is_err());
        let over: Vec<String> = (0..=MAX_COLORS).map(|i| format!("0x{i:06X}")).collect();
        assert!(parse_colors(&over.join(" ")).is_err());
        // One bad token refuses the WHOLE frame: a half-written ring is worse
        // than none.
        assert!(parse_colors("0xFF0000 nope 0x00FF00").is_err());
    }
}
