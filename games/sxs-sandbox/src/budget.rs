//! PS1/N64 art and LRU memory budget manifest (`game.toml`) parser and validator.

use core::fmt;
use std::collections::BTreeSet;

use owo_engine_asset::{
    BakeBudgets, DEFAULT_MAX_CHUNK_VRAM_BYTES, DEFAULT_MAX_CORE_PACK_BYTES, DEFAULT_MAX_HERO_TRIS,
    DEFAULT_MAX_LOCAL_COORD, DEFAULT_MAX_PROP_TRIS, DEFAULT_MAX_SCENE_TRIS,
    DEFAULT_MAX_TEXTURE_DIM, TextureFilter,
};

/// Minimum allowed deterministic fixed tick rate in Hz (`engine.schema.json`: `15..=240`).
pub const MIN_FIXED_TICK_HZ: u16 = 15;
/// Maximum allowed deterministic fixed tick rate in Hz (`engine.schema.json`: `15..=240`).
pub const MAX_FIXED_TICK_HZ: u16 = 240;
/// Minimum progressive `chunk_<blake3>.lpak` LRU cache ceiling in MiB (`engine.schema.json`).
pub const MIN_LRU_CACHE_MB: u32 = 16;
/// Maximum progressive `chunk_<blake3>.lpak` LRU cache ceiling in MiB (`engine.schema.json`).
pub const MAX_LRU_CACHE_MB: u32 = 512;
/// Minimum time-sliced chunk decode + GPU upload frame budget in ms (`engine.schema.json`).
pub const MIN_FRAME_DECODE_BUDGET_MS: u16 = 1;
/// Maximum time-sliced chunk decode + GPU upload frame budget in ms (`engine.schema.json`).
pub const MAX_FRAME_DECODE_BUDGET_MS: u16 = 8;

/// Top-level title identity and deterministic simulation clock metadata (`[game]`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GameMetadata {
    pub id: String,
    pub title: String,
    pub version: String,
    pub fixed_tick_hz: u16,
    pub biomes: Vec<String>,
}

/// PS1/N64 "Limit the Canvas" bake-time art budgets (`[budgets.art]`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ArtBudgets {
    pub max_hero_tris: u32,
    pub max_prop_tris: u32,
    pub max_scene_tris: u32,
    pub max_texture_dim: u16,
    pub clut_bits: u8,
    pub texture_filter: TextureFilter,
    pub allow_pbr_maps: bool,
    pub max_local_coord: i32,
}

/// Streaming `.lpak` and LRU cache memory budgets (`[budgets.memory]`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MemoryBudgets {
    pub max_core_pack_bytes: u64,
    pub max_chunk_vram_bytes: u32,
    pub lru_cache_mb: u32,
    pub frame_decode_budget_ms: u16,
}

/// Validated `game.toml` manifest.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GameConfig {
    pub game: GameMetadata,
    pub art: ArtBudgets,
    pub memory: MemoryBudgets,
}

impl GameConfig {
    /// Convert validated `game.toml` ceilings into [`owo_engine_asset::BakeBudgets`].
    #[inline]
    pub const fn to_bake_budgets(&self) -> BakeBudgets {
        BakeBudgets {
            max_hero_tris: self.art.max_hero_tris,
            max_prop_tris: self.art.max_prop_tris,
            max_scene_tris: self.art.max_scene_tris,
            max_texture_dim: self.art.max_texture_dim,
            max_chunk_vram_bytes: self.memory.max_chunk_vram_bytes,
            max_core_pack_bytes: self.memory.max_core_pack_bytes,
            max_local_coord: self.art.max_local_coord,
        }
    }
}

/// Fail-closed `game.toml` parsing and budget validation error.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum BudgetError {
    Syntax {
        line: usize,
        detail: String,
    },
    UnknownSection {
        line: usize,
        section: String,
    },
    DuplicateSection {
        line: usize,
        section: &'static str,
    },
    UnknownKey {
        line: usize,
        section: &'static str,
        key: String,
    },
    DuplicateKey {
        line: usize,
        section: &'static str,
        key: String,
    },
    MissingKey {
        section: &'static str,
        key: &'static str,
    },
    InvalidValue {
        field: &'static str,
        detail: String,
    },
    OutOfBudget {
        field: &'static str,
        detail: String,
    },
}

impl fmt::Display for BudgetError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Syntax { line, detail } => write!(f, "game.toml:{line}: syntax error: {detail}"),
            Self::UnknownSection { line, section } => {
                write!(f, "game.toml:{line}: unknown section [{section}]")
            }
            Self::DuplicateSection { line, section } => {
                write!(f, "game.toml:{line}: duplicate section [{section}]")
            }
            Self::UnknownKey { line, section, key } => {
                write!(f, "game.toml:{line}: unknown key '{key}' in [{section}]")
            }
            Self::DuplicateKey { line, section, key } => {
                write!(f, "game.toml:{line}: duplicate key '{key}' in [{section}]")
            }
            Self::MissingKey { section, key } => {
                write!(f, "game.toml: missing required key '{key}' in [{section}]")
            }
            Self::InvalidValue { field, detail } => {
                write!(f, "game.toml: invalid value for '{field}': {detail}")
            }
            Self::OutOfBudget { field, detail } => {
                write!(f, "game.toml: budget exceeded for '{field}': {detail}")
            }
        }
    }
}

impl core::error::Error for BudgetError {}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Section {
    Game = 0,
    BudgetsArt = 1,
    BudgetsMemory = 2,
}

impl Section {
    const fn name(self) -> &'static str {
        match self {
            Self::Game => "game",
            Self::BudgetsArt => "budgets.art",
            Self::BudgetsMemory => "budgets.memory",
        }
    }

    const fn index(self) -> usize {
        self as usize
    }
}

#[derive(Default)]
struct RawConfig {
    id: Option<String>,
    title: Option<String>,
    version: Option<String>,
    fixed_tick_hz: Option<u64>,
    biomes: Option<Vec<String>>,

    max_hero_tris: Option<u64>,
    max_prop_tris: Option<u64>,
    max_scene_tris: Option<u64>,
    max_texture_dim: Option<u64>,
    clut_bits: Option<u64>,
    texture_filter: Option<String>,
    allow_pbr_maps: Option<bool>,
    max_local_coord: Option<u64>,

    max_core_pack_bytes: Option<u64>,
    max_chunk_vram_bytes: Option<u64>,
    lru_cache_mb: Option<u64>,
    frame_decode_budget_ms: Option<u64>,
}

fn set_once<T>(
    slot: &mut Option<T>,
    value: T,
    line: usize,
    section: Section,
    key: &str,
) -> Result<(), BudgetError> {
    if slot.is_some() {
        return Err(BudgetError::DuplicateKey {
            line,
            section: section.name(),
            key: key.to_owned(),
        });
    }
    *slot = Some(value);
    Ok(())
}

fn require<T>(slot: Option<T>, section: &'static str, key: &'static str) -> Result<T, BudgetError> {
    slot.ok_or(BudgetError::MissingKey { section, key })
}

fn require_in_range<T: TryFrom<u64>>(
    slot: Option<u64>,
    section: &'static str,
    field: &'static str,
    min: u64,
    max: u64,
) -> Result<T, BudgetError> {
    let val = require(slot, section, field)?;
    if val < min || val > max {
        return Err(BudgetError::OutOfBudget {
            field,
            detail: format!("{val} is outside allowed range {min}..={max}"),
        });
    }
    T::try_from(val).map_err(|_| BudgetError::OutOfBudget {
        field,
        detail: format!("{val} does not fit target integer width"),
    })
}

fn strip_comment(line: &str) -> &str {
    let mut in_quotes = false;
    let mut escaped = false;
    for (idx, ch) in line.char_indices() {
        if in_quotes {
            if escaped {
                escaped = false;
            } else if ch == '\\' {
                escaped = true;
            } else if ch == '"' {
                in_quotes = false;
            }
        } else if ch == '"' {
            in_quotes = true;
        } else if ch == '#' {
            return &line[..idx];
        }
    }
    line
}

fn parse_string(raw: &str, line: usize) -> Result<String, BudgetError> {
    let trimmed = raw.trim();
    if trimmed.len() < 2 || !trimmed.starts_with('"') || !trimmed.ends_with('"') {
        return Err(BudgetError::Syntax {
            line,
            detail: format!("expected quoted string, got `{trimmed}`"),
        });
    }
    let inner = &trimmed[1..trimmed.len() - 1];
    let mut out = String::with_capacity(inner.len());
    let mut chars = inner.chars();
    while let Some(ch) = chars.next() {
        if ch.is_control() && ch != '\t' {
            return Err(BudgetError::Syntax {
                line,
                detail: "control characters are forbidden inside strings".to_owned(),
            });
        }
        if ch == '\\' {
            match chars.next() {
                Some('"') => out.push('"'),
                Some('\\') => out.push('\\'),
                Some(other) => {
                    return Err(BudgetError::Syntax {
                        line,
                        detail: format!("unsupported escape `\\{other}`"),
                    });
                }
                None => {
                    return Err(BudgetError::Syntax {
                        line,
                        detail: "unterminated escape sequence".to_owned(),
                    });
                }
            }
        } else if ch == '"' {
            return Err(BudgetError::Syntax {
                line,
                detail: "unescaped quote inside string".to_owned(),
            });
        } else {
            out.push(ch);
        }
    }
    Ok(out)
}

fn parse_u64(raw: &str, line: usize, field: &'static str) -> Result<u64, BudgetError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(BudgetError::Syntax {
            line,
            detail: format!("empty integer value for `{field}`"),
        });
    }
    if trimmed.contains('.') || trimmed.contains('e') || trimmed.contains('E') {
        return Err(BudgetError::InvalidValue {
            field,
            detail: format!("floating-point literals are forbidden (`{trimmed}`)"),
        });
    }
    let bytes = trimmed.as_bytes();
    if !bytes.iter().all(|b| b.is_ascii_digit() || *b == b'_')
        || bytes[0] == b'_'
        || bytes[bytes.len() - 1] == b'_'
        || bytes.windows(2).any(|w| w == b"__")
        || (bytes.len() > 1 && bytes[0] == b'0')
    {
        return Err(BudgetError::InvalidValue {
            field,
            detail: format!("expected canonical unsigned integer, got `{trimmed}`"),
        });
    }
    let parsed = if bytes.contains(&b'_') {
        let clean: String = trimmed.chars().filter(|&c| c != '_').collect();
        clean.parse::<u64>()
    } else {
        trimmed.parse::<u64>()
    };
    parsed.map_err(|_| BudgetError::InvalidValue {
        field,
        detail: format!("integer overflow or invalid literal `{trimmed}`"),
    })
}

fn parse_bool(raw: &str, line: usize, field: &'static str) -> Result<bool, BudgetError> {
    match raw.trim() {
        "true" => Ok(true),
        "false" => Ok(false),
        other => Err(BudgetError::InvalidValue {
            field,
            detail: format!("line {line}: expected boolean, got `{other}`"),
        }),
    }
}

fn parse_string_array(raw: &str, line: usize) -> Result<Vec<String>, BudgetError> {
    let trimmed = raw.trim();
    if !trimmed.starts_with('[') || !trimmed.ends_with(']') {
        return Err(BudgetError::Syntax {
            line,
            detail: format!("expected string array `[...]`, got `{trimmed}`"),
        });
    }
    let inner = trimmed[1..trimmed.len() - 1].trim();
    if inner.is_empty() {
        return Ok(Vec::new());
    }

    let mut items = Vec::new();
    let mut start = 0_usize;
    let mut in_quotes = false;
    let mut escaped = false;
    for (idx, ch) in inner.char_indices() {
        if in_quotes {
            if escaped {
                escaped = false;
            } else if ch == '\\' {
                escaped = true;
            } else if ch == '"' {
                in_quotes = false;
            }
        } else if ch == '"' {
            in_quotes = true;
        } else if ch == ',' {
            let piece = inner[start..idx].trim();
            if piece.is_empty() {
                return Err(BudgetError::Syntax {
                    line,
                    detail: "empty element in string array".to_owned(),
                });
            }
            items.push(parse_string(piece, line)?);
            start = idx + 1;
        }
    }
    let tail = inner[start..].trim();
    if !tail.is_empty() {
        items.push(parse_string(tail, line)?);
    }
    Ok(items)
}

fn is_valid_slug(s: &str) -> bool {
    !s.is_empty()
        && s.bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
        && !s.starts_with('-')
        && !s.ends_with('-')
}

/// Parse and validate a `game.toml` manifest against the engine PS1/N64 art and LRU budgets.
pub fn parse_and_validate_game_toml(input: &str) -> Result<GameConfig, BudgetError> {
    if input.bytes().any(|b| b == 0) {
        return Err(BudgetError::Syntax {
            line: 1,
            detail: "NUL byte forbidden in game.toml".to_owned(),
        });
    }

    let mut raw = RawConfig::default();
    let mut current: Option<Section> = None;
    let mut seen_sections = [false; 3];

    for (idx, line_raw) in input.lines().enumerate() {
        let line_no = idx + 1;
        let line = strip_comment(line_raw).trim();
        if line.is_empty() {
            continue;
        }
        if line.starts_with('[') {
            if !line.ends_with(']') {
                return Err(BudgetError::Syntax {
                    line: line_no,
                    detail: "unclosed section header".to_owned(),
                });
            }
            let name = line[1..line.len() - 1].trim();
            let sec = match name {
                "game" => Section::Game,
                "budgets.art" => Section::BudgetsArt,
                "budgets.memory" => Section::BudgetsMemory,
                _ => {
                    return Err(BudgetError::UnknownSection {
                        line: line_no,
                        section: name.to_owned(),
                    });
                }
            };
            if seen_sections[sec.index()] {
                return Err(BudgetError::DuplicateSection {
                    line: line_no,
                    section: sec.name(),
                });
            }
            seen_sections[sec.index()] = true;
            current = Some(sec);
            continue;
        }

        let section = current.ok_or_else(|| BudgetError::Syntax {
            line: line_no,
            detail: "key-value pair before any [section] header".to_owned(),
        })?;
        let (k_raw, v_raw) = line.split_once('=').ok_or_else(|| BudgetError::Syntax {
            line: line_no,
            detail: format!("expected `key = value`, got `{line}`"),
        })?;
        let key = k_raw.trim();

        match (section, key) {
            (Section::Game, "id") => {
                set_once(
                    &mut raw.id,
                    parse_string(v_raw, line_no)?,
                    line_no,
                    section,
                    key,
                )?;
            }
            (Section::Game, "title") => {
                set_once(
                    &mut raw.title,
                    parse_string(v_raw, line_no)?,
                    line_no,
                    section,
                    key,
                )?;
            }
            (Section::Game, "version") => {
                set_once(
                    &mut raw.version,
                    parse_string(v_raw, line_no)?,
                    line_no,
                    section,
                    key,
                )?;
            }
            (Section::Game, "biomes") => {
                set_once(
                    &mut raw.biomes,
                    parse_string_array(v_raw, line_no)?,
                    line_no,
                    section,
                    key,
                )?;
            }
            (Section::BudgetsArt, "texture_filter") => {
                set_once(
                    &mut raw.texture_filter,
                    parse_string(v_raw, line_no)?,
                    line_no,
                    section,
                    key,
                )?;
            }
            (Section::BudgetsArt, "allow_pbr_maps") => {
                set_once(
                    &mut raw.allow_pbr_maps,
                    parse_bool(v_raw, line_no, "allow_pbr_maps")?,
                    line_no,
                    section,
                    key,
                )?;
            }
            _ => {
                let (slot, field): (&mut Option<u64>, &'static str) = match (section, key) {
                    (Section::Game, "fixed_tick_hz") => (&mut raw.fixed_tick_hz, "fixed_tick_hz"),
                    (Section::BudgetsArt, "max_hero_tris") => {
                        (&mut raw.max_hero_tris, "max_hero_tris")
                    }
                    (Section::BudgetsArt, "max_prop_tris") => {
                        (&mut raw.max_prop_tris, "max_prop_tris")
                    }
                    (Section::BudgetsArt, "max_scene_tris") => {
                        (&mut raw.max_scene_tris, "max_scene_tris")
                    }
                    (Section::BudgetsArt, "max_texture_dim") => {
                        (&mut raw.max_texture_dim, "max_texture_dim")
                    }
                    (Section::BudgetsArt, "clut_bits") => (&mut raw.clut_bits, "clut_bits"),
                    (Section::BudgetsArt, "max_local_coord") => {
                        (&mut raw.max_local_coord, "max_local_coord")
                    }
                    (Section::BudgetsMemory, "max_core_pack_bytes") => {
                        (&mut raw.max_core_pack_bytes, "max_core_pack_bytes")
                    }
                    (Section::BudgetsMemory, "max_chunk_vram_bytes") => {
                        (&mut raw.max_chunk_vram_bytes, "max_chunk_vram_bytes")
                    }
                    (Section::BudgetsMemory, "lru_cache_mb") => {
                        (&mut raw.lru_cache_mb, "lru_cache_mb")
                    }
                    (Section::BudgetsMemory, "frame_decode_budget_ms") => {
                        (&mut raw.frame_decode_budget_ms, "frame_decode_budget_ms")
                    }
                    _ => {
                        return Err(BudgetError::UnknownKey {
                            line: line_no,
                            section: section.name(),
                            key: key.to_owned(),
                        });
                    }
                };
                set_once(
                    slot,
                    parse_u64(v_raw, line_no, field)?,
                    line_no,
                    section,
                    key,
                )?;
            }
        }
    }

    let id = require(raw.id, "game", "id")?;
    if !is_valid_slug(&id) {
        return Err(BudgetError::InvalidValue {
            field: "id",
            detail: format!("must be lowercase alphanumeric/hyphen slug, got `{id}`"),
        });
    }
    let title = require(raw.title, "game", "title")?;
    if title.trim().is_empty() {
        return Err(BudgetError::InvalidValue {
            field: "title",
            detail: "title must not be empty".to_owned(),
        });
    }
    let version = require(raw.version, "game", "version")?;
    if version.trim().is_empty() {
        return Err(BudgetError::InvalidValue {
            field: "version",
            detail: "version must not be empty".to_owned(),
        });
    }
    let fixed_tick_hz: u16 = require_in_range(
        raw.fixed_tick_hz,
        "game",
        "fixed_tick_hz",
        u64::from(MIN_FIXED_TICK_HZ),
        u64::from(MAX_FIXED_TICK_HZ),
    )?;

    let biomes = require(raw.biomes, "game", "biomes")?;
    if biomes.is_empty() {
        return Err(BudgetError::InvalidValue {
            field: "biomes",
            detail: "biomes list must not be empty".to_owned(),
        });
    }
    let mut seen_biomes = BTreeSet::new();
    for biome in &biomes {
        if !is_valid_slug(biome) {
            return Err(BudgetError::InvalidValue {
                field: "biomes",
                detail: format!("invalid biome slug `{biome}`"),
            });
        }
        if !seen_biomes.insert(biome.as_str()) {
            return Err(BudgetError::InvalidValue {
                field: "biomes",
                detail: format!("duplicate biome `{biome}`"),
            });
        }
    }

    let max_hero_tris: u32 = require_in_range(
        raw.max_hero_tris,
        "budgets.art",
        "max_hero_tris",
        1,
        u64::from(DEFAULT_MAX_HERO_TRIS),
    )?;
    let max_prop_tris: u32 = require_in_range(
        raw.max_prop_tris,
        "budgets.art",
        "max_prop_tris",
        1,
        u64::from(DEFAULT_MAX_PROP_TRIS),
    )?;
    let max_scene_tris: u32 = require_in_range(
        raw.max_scene_tris,
        "budgets.art",
        "max_scene_tris",
        1,
        u64::from(DEFAULT_MAX_SCENE_TRIS),
    )?;

    if max_prop_tris > max_hero_tris {
        return Err(BudgetError::OutOfBudget {
            field: "max_prop_tris",
            detail: format!(
                "max_prop_tris ({max_prop_tris}) exceeds max_hero_tris ({max_hero_tris})"
            ),
        });
    }
    if max_hero_tris > max_scene_tris {
        return Err(BudgetError::OutOfBudget {
            field: "max_hero_tris",
            detail: format!(
                "max_hero_tris ({max_hero_tris}) exceeds max_scene_tris ({max_scene_tris})"
            ),
        });
    }

    let max_texture_dim: u16 = require_in_range(
        raw.max_texture_dim,
        "budgets.art",
        "max_texture_dim",
        1,
        u64::from(DEFAULT_MAX_TEXTURE_DIM),
    )?;
    if !max_texture_dim.is_power_of_two() {
        return Err(BudgetError::OutOfBudget {
            field: "max_texture_dim",
            detail: format!("{max_texture_dim} is not a power of two"),
        });
    }

    let clut_bits = match require(raw.clut_bits, "budgets.art", "clut_bits")? {
        4 => 4_u8,
        8 => 8_u8,
        other => {
            return Err(BudgetError::OutOfBudget {
                field: "clut_bits",
                detail: format!("must be 4 or 8 indexed CLUT bits, got {other}"),
            });
        }
    };

    let filter_str = require(raw.texture_filter, "budgets.art", "texture_filter")?;
    let texture_filter = match filter_str.as_str() {
        "nearest" => TextureFilter::Nearest,
        "linear" => {
            return Err(BudgetError::OutOfBudget {
                field: "texture_filter",
                detail: "linear texture filtering is forbidden by PS1/N64 gate; use \"nearest\""
                    .to_owned(),
            });
        }
        other => {
            return Err(BudgetError::InvalidValue {
                field: "texture_filter",
                detail: format!("unknown texture_filter `{other}`"),
            });
        }
    };

    let allow_pbr_maps = require(raw.allow_pbr_maps, "budgets.art", "allow_pbr_maps")?;
    if allow_pbr_maps {
        return Err(BudgetError::OutOfBudget {
            field: "allow_pbr_maps",
            detail: "4K PBR maps are forbidden by PS1/N64 gate; allow_pbr_maps must be false"
                .to_owned(),
        });
    }

    let max_local_coord: i32 = require_in_range(
        raw.max_local_coord,
        "budgets.art",
        "max_local_coord",
        1,
        u64::from(DEFAULT_MAX_LOCAL_COORD.unsigned_abs()),
    )?;
    let max_core_pack_bytes: u64 = require_in_range(
        raw.max_core_pack_bytes,
        "budgets.memory",
        "max_core_pack_bytes",
        1,
        DEFAULT_MAX_CORE_PACK_BYTES,
    )?;
    let max_chunk_vram_bytes: u32 = require_in_range(
        raw.max_chunk_vram_bytes,
        "budgets.memory",
        "max_chunk_vram_bytes",
        1,
        u64::from(DEFAULT_MAX_CHUNK_VRAM_BYTES),
    )?;
    let lru_cache_mb: u32 = require_in_range(
        raw.lru_cache_mb,
        "budgets.memory",
        "lru_cache_mb",
        u64::from(MIN_LRU_CACHE_MB),
        u64::from(MAX_LRU_CACHE_MB),
    )?;
    let frame_decode_budget_ms: u16 = require_in_range(
        raw.frame_decode_budget_ms,
        "budgets.memory",
        "frame_decode_budget_ms",
        u64::from(MIN_FRAME_DECODE_BUDGET_MS),
        u64::from(MAX_FRAME_DECODE_BUDGET_MS),
    )?;

    Ok(GameConfig {
        game: GameMetadata {
            id,
            title,
            version,
            fixed_tick_hz,
            biomes,
        },
        art: ArtBudgets {
            max_hero_tris,
            max_prop_tris,
            max_scene_tris,
            max_texture_dim,
            clut_bits,
            texture_filter,
            allow_pbr_maps,
            max_local_coord,
        },
        memory: MemoryBudgets {
            max_core_pack_bytes,
            max_chunk_vram_bytes,
            lru_cache_mb,
            frame_decode_budget_ms,
        },
    })
}
