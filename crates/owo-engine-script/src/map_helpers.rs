//! Deterministic `BTreeMap`-backed ordered-map iteration helpers for Rhai.
//!
//! Because [`crate::OrderedMap`] is statically proven to be `BTreeMap`, iterating
//! over it yields entries in canonical ascending lexicographical key order across
//! native and `wasm32` targets.

use rhai::{
    Array, Dynamic, Engine, EvalAltResult, FnPtr, ImmutableString, NativeCallContext, Position,
};

use crate::OrderedMap;

fn data_too_large(kind: &str) -> Box<EvalAltResult> {
    EvalAltResult::ErrorDataTooLarge(kind.into(), Position::NONE).into()
}

fn check_map_cap(ctx: &NativeCallContext, map: &OrderedMap) -> Result<(), Box<EvalAltResult>> {
    let cap = ctx.engine().max_map_size();
    if cap > 0 && map.len() > cap {
        return Err(data_too_large("Size of object map"));
    }
    Ok(())
}

fn check_array_cap(ctx: &NativeCallContext, needed: usize) -> Result<(), Box<EvalAltResult>> {
    let cap = ctx.engine().max_array_size();
    if cap > 0 && needed > cap {
        return Err(data_too_large("Size of array"));
    }
    Ok(())
}

fn track_value_caps(
    ctx: &NativeCallContext,
    value: &Dynamic,
    total_strings: &mut usize,
    total_arrays: &mut usize,
    total_maps: &mut usize,
) -> Result<(), Box<EvalAltResult>> {
    if let Some(s) = value.read_lock::<ImmutableString>() {
        *total_strings = total_strings.saturating_add(s.len());
        let cap = ctx.engine().max_string_size();
        if cap > 0 && *total_strings > cap {
            return Err(data_too_large("Length of string"));
        }
    } else if let Some(arr) = value.read_lock::<Array>() {
        *total_arrays = total_arrays.saturating_add(arr.len());
        check_array_cap(ctx, *total_arrays)?;
    } else if let Some(m) = value.read_lock::<OrderedMap>() {
        *total_maps = total_maps.saturating_add(m.len());
        let cap = ctx.engine().max_map_size();
        if cap > 0 && *total_maps > cap {
            return Err(data_too_large("Size of object map"));
        }
    }
    Ok(())
}

/// Registers deterministic `BTreeMap`-backed ordered-map helpers into `engine`.
pub(crate) fn register_ordered_map_helpers(engine: &mut Engine) {
    engine.register_fn("ordered_map", OrderedMap::new);

    engine.register_fn(
        "ordered_keys",
        |ctx: NativeCallContext, map: OrderedMap| -> Result<Array, Box<EvalAltResult>> {
            check_map_cap(&ctx, &map)?;
            check_array_cap(&ctx, map.len())?;
            Ok(map
                .into_keys()
                .map(|k| Dynamic::from(ImmutableString::from(k)))
                .collect())
        },
    );

    engine.register_fn(
        "ordered_values",
        |ctx: NativeCallContext, map: OrderedMap| -> Result<Array, Box<EvalAltResult>> {
            check_map_cap(&ctx, &map)?;
            check_array_cap(&ctx, map.len())?;
            Ok(map.into_values().collect())
        },
    );

    engine.register_fn(
        "ordered_entries",
        |ctx: NativeCallContext, map: OrderedMap| -> Result<Array, Box<EvalAltResult>> {
            check_map_cap(&ctx, &map)?;
            // Each entry allocates a 2-element pair array plus its slot in the outer array.
            check_array_cap(&ctx, map.len().saturating_mul(3))?;
            Ok(map
                .into_iter()
                .map(|(k, v)| Dynamic::from(vec![Dynamic::from(ImmutableString::from(k)), v]))
                .collect())
        },
    );

    engine.register_fn(
        "ordered_for_each",
        |ctx: NativeCallContext,
         map: OrderedMap,
         callback: FnPtr|
         -> Result<(), Box<EvalAltResult>> {
            check_map_cap(&ctx, &map)?;
            for (k, v) in map {
                let key = ImmutableString::from(k);
                let _: Dynamic = callback.call_within_context(&ctx, (key, v))?;
            }
            Ok(())
        },
    );

    engine.register_fn(
        "ordered_fold",
        |ctx: NativeCallContext,
         map: OrderedMap,
         init: Dynamic,
         callback: FnPtr|
         -> Result<Dynamic, Box<EvalAltResult>> {
            check_map_cap(&ctx, &map)?;
            let mut acc = init;
            for (k, v) in map {
                let key = ImmutableString::from(k);
                acc = callback.call_within_context(&ctx, (acc, key, v))?;
            }
            Ok(acc)
        },
    );

    engine.register_fn(
        "ordered_map_values",
        |ctx: NativeCallContext,
         map: OrderedMap,
         callback: FnPtr|
         -> Result<OrderedMap, Box<EvalAltResult>> {
            check_map_cap(&ctx, &map)?;
            let mut out = OrderedMap::new();
            let mut total_strings = 0_usize;
            let mut total_arrays = 0_usize;
            let mut total_maps = map.len();
            for (k, v) in map {
                let key = ImmutableString::from(k.clone());
                let mapped: Dynamic = callback.call_within_context(&ctx, (key, v))?;
                track_value_caps(
                    &ctx,
                    &mapped,
                    &mut total_strings,
                    &mut total_arrays,
                    &mut total_maps,
                )?;
                out.insert(k, mapped);
            }
            Ok(out)
        },
    );

    engine.register_fn(
        "ordered_filter",
        |ctx: NativeCallContext,
         map: OrderedMap,
         predicate: FnPtr|
         -> Result<OrderedMap, Box<EvalAltResult>> {
            check_map_cap(&ctx, &map)?;
            let mut out = OrderedMap::new();
            for (k, v) in map {
                let key = ImmutableString::from(k.clone());
                let keep: Dynamic = predicate.call_within_context(&ctx, (key, v.clone()))?;
                let keep_bool = keep.as_bool().map_err(|_| {
                    EvalAltResult::ErrorMismatchDataType(
                        "bool".into(),
                        keep.type_name().into(),
                        Position::NONE,
                    )
                })?;
                if keep_bool {
                    out.insert(k, v);
                }
            }
            Ok(out)
        },
    );
}
