//! Deterministic zero-float, zero-`i128` math type bindings for Rhai.
//!
//! Registers [`Fixed`], [`WorldCoord`] (exposed to Rhai as `WorldFixed`, add/sub
//! and rebasing only), [`Angle`] (BAM), and [`FxVec3`] constructors, operators,
//! and core methods directly delegating to `owo-engine-math`.

use owo_engine_math::{Angle, Fixed, FxVec3, WorldCoord};
use rhai::{Engine, EvalAltResult, Position};

fn arithmetic_err(msg: String) -> Box<EvalAltResult> {
    EvalAltResult::ErrorArithmetic(msg, Position::NONE).into()
}

fn i64_to_fixed_saturating(v: i64) -> Fixed {
    let clamped = v.clamp(i64::from(i32::MIN), i64::from(i32::MAX));
    let narrow = i32::try_from(clamped).unwrap_or(0);
    Fixed::saturating_from_int(narrow)
}

/// Registers `Fixed`, `WorldFixed` (`WorldCoord`), `Angle` BAM, and `FxVec3`
/// into `engine`.
pub(crate) fn register_math_types(engine: &mut Engine) {
    register_fixed(engine);
    register_world_fixed(engine);
    register_angle(engine);
    register_fx_vec3(engine);
}

fn register_fixed(engine: &mut Engine) {
    engine.register_type_with_name::<Fixed>("Fixed");

    // Constructors & constants
    engine.register_fn("fixed", i64_to_fixed_saturating);
    engine.register_fn(
        "fixed_bits",
        |bits: i64| -> Result<Fixed, Box<EvalAltResult>> {
            let raw = i32::try_from(bits)
                .map_err(|_| arithmetic_err(format!("Fixed bits {bits} out of i32 range")))?;
            Ok(Fixed::from_bits(raw))
        },
    );
    engine.register_fn(
        "fixed_ratio",
        |num: i64, den: i64| -> Result<Fixed, Box<EvalAltResult>> {
            let n = i32::try_from(num).map_err(|_| {
                arithmetic_err(format!("Fixed ratio numerator {num} out of i32 range"))
            })?;
            let d = i32::try_from(den).map_err(|_| {
                arithmetic_err(format!("Fixed ratio denominator {den} out of i32 range"))
            })?;
            Fixed::from_ratio(n, d).ok_or_else(|| {
                arithmetic_err(format!("Fixed ratio {n}/{d} division by zero or overflow"))
            })
        },
    );
    engine.register_fn("fixed_zero", || Fixed::ZERO);
    engine.register_fn("fixed_one", || Fixed::ONE);
    engine.register_fn("fixed_half", || Fixed::HALF);
    engine.register_fn("fixed_min", || Fixed::MIN);
    engine.register_fn("fixed_max", || Fixed::MAX);

    // Saturating arithmetic operators (bit-exact with Rust `owo-engine-math`)
    engine.register_fn("+", |a: Fixed, b: Fixed| a + b);
    engine.register_fn("-", |a: Fixed, b: Fixed| a - b);
    engine.register_fn("*", |a: Fixed, b: Fixed| a * b);
    engine.register_fn("/", |a: Fixed, b: Fixed| a / b);
    engine.register_fn("-", |a: Fixed| -a);

    // Comparisons
    engine.register_fn("==", |a: Fixed, b: Fixed| a == b);
    engine.register_fn("!=", |a: Fixed, b: Fixed| a != b);
    engine.register_fn("<", |a: Fixed, b: Fixed| a < b);
    engine.register_fn("<=", |a: Fixed, b: Fixed| a <= b);
    engine.register_fn(">", |a: Fixed, b: Fixed| a > b);
    engine.register_fn(">=", |a: Fixed, b: Fixed| a >= b);

    // Methods & conversions
    engine.register_fn("to_bits", |a: Fixed| i64::from(a.to_bits()));
    engine.register_fn("to_int_floor", |a: Fixed| i64::from(a.to_int_floor()));
    engine.register_fn("to_int_trunc", |a: Fixed| i64::from(a.to_int_trunc()));
    engine.register_fn("to_int_round", |a: Fixed| i64::from(a.to_int_round()));
    engine.register_fn("fract", Fixed::fract);
    engine.register_fn("abs", Fixed::saturating_abs);
    engine.register_fn("signum", Fixed::signum);
    engine.register_fn("min", Fixed::min);
    engine.register_fn("max", Fixed::max);
    engine.register_fn("clamp", Fixed::clamp);
    engine.register_fn("sqrt", Fixed::sqrt);
    engine.register_fn("to_world", WorldCoord::from_fixed);
    engine.register_fn("to_string", |a: Fixed| format!("Fixed({})", a.to_bits()));
}

fn register_world_fixed(engine: &mut Engine) {
    engine.register_type_with_name::<WorldCoord>("WorldFixed");

    // Constructors
    engine.register_fn("world_fixed", WorldCoord::saturating_from_int);
    engine.register_fn("world_fixed_bits", WorldCoord::from_bits);
    engine.register_fn("world_fixed_from_fixed", WorldCoord::from_fixed);

    // Add / Sub / Neg ONLY — `*` and `/` are intentionally omitted to enforce
    // the zero-i128 world-coordinate invariant at the Rhai boundary.
    engine.register_fn("+", |a: WorldCoord, b: WorldCoord| a + b);
    engine.register_fn("-", |a: WorldCoord, b: WorldCoord| a - b);
    engine.register_fn("+", |a: WorldCoord, b: Fixed| a.saturating_add_fixed(b));
    engine.register_fn("-", |a: WorldCoord, b: Fixed| a.saturating_sub_fixed(b));
    engine.register_fn("-", |a: WorldCoord| -a);

    // Comparisons
    engine.register_fn("==", |a: WorldCoord, b: WorldCoord| a == b);
    engine.register_fn("!=", |a: WorldCoord, b: WorldCoord| a != b);
    engine.register_fn("<", |a: WorldCoord, b: WorldCoord| a < b);
    engine.register_fn("<=", |a: WorldCoord, b: WorldCoord| a <= b);
    engine.register_fn(">", |a: WorldCoord, b: WorldCoord| a > b);
    engine.register_fn(">=", |a: WorldCoord, b: WorldCoord| a >= b);

    // Methods & rebasing
    engine.register_fn("to_bits", WorldCoord::to_bits);
    engine.register_fn("to_int_floor", WorldCoord::to_int_floor);
    engine.register_fn("to_int_trunc", WorldCoord::to_int_trunc);
    engine.register_fn("abs", WorldCoord::saturating_abs);
    engine.register_fn("min", WorldCoord::min);
    engine.register_fn("max", WorldCoord::max);
    engine.register_fn("clamp", WorldCoord::clamp);
    engine.register_fn("rebase_to_fixed", WorldCoord::rebase_to_fixed);
    engine.register_fn("to_fixed_saturating", WorldCoord::to_fixed_saturating);
    engine.register_fn("to_string", |a: WorldCoord| {
        format!("WorldFixed({})", a.to_bits())
    });
}

fn register_angle(engine: &mut Engine) {
    engine.register_type_with_name::<Angle>("Angle");

    // Constructors
    engine.register_fn(
        "angle_bits",
        |bits: i64| -> Result<Angle, Box<EvalAltResult>> {
            let raw = u32::try_from(bits)
                .map_err(|_| arithmetic_err(format!("Angle bits {bits} out of u32 range")))?;
            Ok(Angle::from_bits(raw))
        },
    );
    engine.register_fn("angle_deg", |deg: i64| {
        let rem = deg.rem_euclid(360);
        let rem_i32 = i32::try_from(rem).unwrap_or(0);
        Angle::from_degrees_int(rem_i32)
    });
    engine.register_fn("angle_deg_fixed", Angle::from_degrees_fixed);

    // Wrapping BAM operators
    engine.register_fn("+", |a: Angle, b: Angle| a + b);
    engine.register_fn("-", |a: Angle, b: Angle| a - b);
    engine.register_fn("-", |a: Angle| -a);

    // Comparisons
    engine.register_fn("==", |a: Angle, b: Angle| a == b);
    engine.register_fn("!=", |a: Angle, b: Angle| a != b);
    engine.register_fn("<", |a: Angle, b: Angle| a < b);
    engine.register_fn("<=", |a: Angle, b: Angle| a <= b);
    engine.register_fn(">", |a: Angle, b: Angle| a > b);
    engine.register_fn(">=", |a: Angle, b: Angle| a >= b);

    // Methods
    engine.register_fn("to_bits", |a: Angle| i64::from(a.to_bits()));
    engine.register_fn("to_degrees_fixed", Angle::to_degrees_fixed);
    engine.register_fn("octant", |a: Angle| i64::from(a.octant()));
    engine.register_fn("quadrant", |a: Angle| i64::from(a.quadrant()));
    engine.register_fn("signed_diff", |a: Angle, other: Angle| {
        i64::from(a.signed_diff(other))
    });
    engine.register_fn("abs_diff", |a: Angle, other: Angle| {
        i64::from(a.abs_diff(other))
    });
    engine.register_fn("sin_fixed", |a: Angle| a.sin().to_fixed());
    engine.register_fn("cos_fixed", |a: Angle| a.cos().to_fixed());
    engine.register_fn("to_string", |a: Angle| format!("Angle({})", a.to_bits()));
}

fn register_fx_vec3(engine: &mut Engine) {
    engine.register_type_with_name::<FxVec3>("FxVec3");

    // Constructors
    engine.register_fn("fx_vec3", FxVec3::new);
    engine.register_fn("fx_vec3_ints", |x: i64, y: i64, z: i64| {
        FxVec3::new(
            i64_to_fixed_saturating(x),
            i64_to_fixed_saturating(y),
            i64_to_fixed_saturating(z),
        )
    });
    engine.register_fn("fx_vec3_splat", FxVec3::splat);

    // Component getters & setters
    engine.register_get_set(
        "x",
        |v: &mut FxVec3| v.x,
        |v: &mut FxVec3, x: Fixed| v.x = x,
    );
    engine.register_get_set(
        "y",
        |v: &mut FxVec3| v.y,
        |v: &mut FxVec3, y: Fixed| v.y = y,
    );
    engine.register_get_set(
        "z",
        |v: &mut FxVec3| v.z,
        |v: &mut FxVec3, z: Fixed| v.z = z,
    );

    // Operators
    engine.register_fn("+", |a: FxVec3, b: FxVec3| a + b);
    engine.register_fn("-", |a: FxVec3, b: FxVec3| a - b);
    engine.register_fn("-", |a: FxVec3| -a);
    engine.register_fn("*", |v: FxVec3, s: Fixed| v.saturating_mul_scalar(s));
    engine.register_fn("*", |s: Fixed, v: FxVec3| v.saturating_mul_scalar(s));
    engine.register_fn("/", |v: FxVec3, s: Fixed| v.saturating_div_scalar(s));
    engine.register_fn("==", |a: FxVec3, b: FxVec3| a == b);
    engine.register_fn("!=", |a: FxVec3, b: FxVec3| a != b);

    // Vector math methods
    engine.register_fn("dot", FxVec3::dot);
    engine.register_fn("cross", FxVec3::cross);
    engine.register_fn("length", FxVec3::length);
    engine.register_fn("length_sq", FxVec3::length_sq);
    engine.register_fn("distance", FxVec3::distance);
    engine.register_fn("normalize_or_zero", FxVec3::normalize_or_zero);
    engine.register_fn("abs", FxVec3::saturating_abs);
    engine.register_fn("min", FxVec3::min);
    engine.register_fn("max", FxVec3::max);
    engine.register_fn("clamp", FxVec3::clamp);
    engine.register_fn("component_mul", FxVec3::component_mul);
    engine.register_fn("to_string", |v: FxVec3| {
        format!(
            "FxVec3({}, {}, {})",
            v.x.to_bits(),
            v.y.to_bits(),
            v.z.to_bits()
        )
    });
}
