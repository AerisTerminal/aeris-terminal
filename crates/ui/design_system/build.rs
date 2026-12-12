#[path = "src/token_compiler.rs"]
mod token_compiler;

use std::{env, fmt::Write as _, fs, path::PathBuf};
use token_compiler::{
    Declarations, cascade, parse_color, parse_theme_blocks, reject_mode_invariant_tokens, resolve,
    source,
};

#[macro_use]
#[path = "src/color_registry.rs"]
mod color_registry;

macro_rules! color_identifiers {
    ($($(#[$meta:meta])* $field:ident => $identifier:literal,)*) => {
        const COLORS: &[&str] = &[$($identifier),*];
    };
}

platform_color_registry!(color_identifiers);

/// The pixel radius scale of the Theme System, smallest first. `--radius-circle` (`50%`) has no
/// pixel value and is checked separately.
const RADII: &[(&str, &str)] = &[
    ("RADIUS_XS", "radius-xs"),
    ("RADIUS_SM", "radius-sm"),
    ("RADIUS_DF", "radius-df"),
    ("RADIUS_LG", "radius-lg"),
    ("RADIUS_XL", "radius-xl"),
    ("RADIUS_2XL", "radius-2xl"),
    ("RADIUS_FULL", "radius-full"),
];

/// Non-color custom properties the token contract owns outside the color registry.
fn is_non_color_token(name: &str) -> bool {
    name == "border-width"
        || ["font-", "radius-"]
            .iter()
            .any(|prefix| name.starts_with(prefix))
}

fn main() {
    println!("cargo:rerun-if-changed=platform.css");
    println!("cargo:rerun-if-changed=src/token_compiler.rs");
    println!("cargo:rerun-if-changed=src/color_registry.rs");
    if let Err(error) = compile_tokens() {
        panic!("invalid platform.css contract: {error}");
    }
}

/// The first, quoted family of a CSS font stack such as `"Inter", sans-serif`.
fn primary_family<'a>(stack: &'a str, property: &str) -> Result<&'a str, String> {
    stack
        .strip_prefix('"')
        .and_then(|value| value.split_once('"').map(|(family, _)| family))
        .ok_or_else(|| format!("--{property} must start with a quoted family"))
}

fn compile_tokens() -> Result<(), String> {
    let css = fs::read_to_string("platform.css").map_err(|error| error.to_string())?;
    let (root, dark_overrides) = parse_theme_blocks(&css)?;
    let dark = cascade(&root, &dark_overrides);
    reject_mode_invariant_tokens(&dark_overrides, ".dark")?;
    require_registered_colors(&root)?;
    require_registered_colors(&dark)?;
    if resolve(&root, "radius-circle")? != "50%" {
        return Err("--radius-circle must be 50%".into());
    }

    let mut output = String::new();
    emit_typography(&mut output, &root)?;
    emit_palette(&mut output, &root, &dark)?;
    emit_layout_metrics(&mut output, &root, &dark)?;

    let path = PathBuf::from(env::var_os("OUT_DIR").ok_or("OUT_DIR is unavailable")?)
        .join("platform_tokens.rs");
    fs::write(path, output).map_err(|error| error.to_string())
}

fn emit_typography(output: &mut String, root: &Declarations) -> Result<(), String> {
    let stack = resolve(root, "font-sans")?;
    emit_string(output, "FONT_STACK", &stack);
    emit_string(output, "FONT_FAMILY", primary_family(&stack, "font-sans")?);
    let numeric_stack = resolve(root, "font-numeric")?;
    emit_string(output, "NUMERIC_FONT_STACK", &numeric_stack);
    emit_string(
        output,
        "NUMERIC_FONT_FAMILY",
        primary_family(&numeric_stack, "font-numeric")?,
    );
    emit_u16(
        output,
        "FONT_WEIGHT_NORMAL",
        &resolve(root, "font-weight-normal")?,
    )?;
    emit_u16(
        output,
        "FONT_WEIGHT_EMPHASIS",
        &resolve(root, "font-weight-emphasis")?,
    )?;
    emit_u16(
        output,
        "FONT_WEIGHT_STRONG",
        &resolve(root, "font-weight-strong")?,
    )?;
    let feature = resolve(root, "font-feature-tabular-numerals")?;
    emit_string(output, "TABULAR_FEATURE", feature.trim_matches('"'));
    Ok(())
}

fn emit_palette(
    output: &mut String,
    root: &Declarations,
    dark: &Declarations,
) -> Result<(), String> {
    writeln!(
        output,
        "/// Number of color tokens `platform.css` declares.
pub const PLATFORM_COLOR_COUNT: usize = {};",
        COLORS.len()
    )
    .expect("writing generated tokens to a String cannot fail");
    emit_colors(output, "LIGHT_COLORS", root)?;
    emit_colors(output, "DARK_COLORS", dark)?;
    emit_sources(output, "LIGHT_COLOR_SOURCES", root)?;
    emit_sources(output, "DARK_COLOR_SOURCES", dark)
}

fn emit_layout_metrics(
    output: &mut String,
    root: &Declarations,
    dark: &Declarations,
) -> Result<(), String> {
    for (constant, token) in RADII {
        emit_pixel_u16(output, constant, &resolve(root, token)?)?;
    }
    emit_pixel_u16(output, "BORDER_WIDTH", &resolve(root, "border-width")?)?;
    if resolve(dark, "border-width")? != resolve(root, "border-width")? {
        return Err("--border-width must be the same in light and dark".into());
    }
    Ok(())
}

/// Every color the stylesheet declares must be projected natively, and every
/// other custom property must belong to a known non-color token family.
fn require_registered_colors(declarations: &Declarations) -> Result<(), String> {
    for name in declarations.keys() {
        if COLORS.contains(&name.as_str()) {
            continue;
        }
        if parse_color(&resolve(declarations, name)?).is_ok() {
            return Err(format!(
                "color --{name} is missing from src/color_registry.rs"
            ));
        }
        if !is_non_color_token(name) {
            return Err(format!("--{name} is not a recognised platform token"));
        }
    }
    Ok(())
}

fn emit_string(output: &mut String, name: &str, value: &str) {
    writeln!(output, "pub(crate) const {name}: &str = {value:?};")
        .expect("writing generated tokens to a String cannot fail");
}

fn emit_u16(output: &mut String, name: &str, value: &str) -> Result<(), String> {
    let value = value
        .parse::<u16>()
        .map_err(|_| format!("{name} must be an integer"))?;
    writeln!(output, "pub(crate) const {name}: u16 = {value};")
        .expect("writing generated tokens to a String cannot fail");
    Ok(())
}

fn emit_pixel_u16(output: &mut String, name: &str, value: &str) -> Result<(), String> {
    let pixels = value
        .strip_suffix("px")
        .ok_or_else(|| format!("{name} must be a px dimension"))?;
    emit_u16(output, name, pixels)
}

const COLOR_ROW: &str = "[[u8; 4]; PLATFORM_COLOR_COUNT]";
const SOURCE_ROW: &str = "[&str; PLATFORM_COLOR_COUNT]";

/// The resolved colors of one palette as a registry-ordered array literal.
fn color_rows(declarations: &Declarations) -> Result<String, String> {
    let mut rows = String::from("[\n");
    for token in COLORS {
        let [r, g, b, a] = parse_color(&resolve(declarations, token)?)?;
        writeln!(rows, "    [{r}, {g}, {b}, {a}],")
            .expect("writing generated tokens to a String cannot fail");
    }
    rows.push(']');
    Ok(rows)
}

/// The source expressions of one palette as a registry-ordered array literal.
fn source_rows(declarations: &Declarations) -> Result<String, String> {
    let mut rows = String::from("[\n");
    for token in COLORS {
        writeln!(rows, "    {:?},", source(declarations, token)?)
            .expect("writing generated tokens to a String cannot fail");
    }
    rows.push(']');
    Ok(rows)
}

fn emit_colors(output: &mut String, name: &str, declarations: &Declarations) -> Result<(), String> {
    writeln!(
        output,
        "pub(crate) const {name}: {COLOR_ROW} = {};",
        color_rows(declarations)?
    )
    .expect("writing generated tokens to a String cannot fail");
    Ok(())
}

fn emit_sources(
    output: &mut String,
    name: &str,
    declarations: &Declarations,
) -> Result<(), String> {
    writeln!(
        output,
        "pub(crate) const {name}: {SOURCE_ROW} = {};",
        source_rows(declarations)?
    )
    .expect("writing generated tokens to a String cannot fail");
    Ok(())
}
