//! Deterministic `BTreeMap`-backed ordered-map iteration helpers for Rhai.
//!
//! Because [`crate::OrderedMap`] is statically proven to be `BTreeMap`, iterating
//! over it yields entries in canonical ascending lexicographical key order across
//! native and `wasm32` targets.

use rhai::{
    Array, Dynamic, Engine, EvalAltResult, FnPtr, ImmutableString, NativeCallContext, Position,
};

use crate::OrderedMap;

/// Registers deterministic `BTreeMap`-backed ordered-map helpers into `engine`.
pub(crate) fn register_ordered_map_helpers(engine: &mut Engine) {
    engine.register_fn("ordered_map", OrderedMap::new);

    engine.register_fn("ordered_keys", |map: OrderedMap| -> Array {
        map.into_keys()
            .map(|k| Dynamic::from(ImmutableString::from(k)))
            .collect()
    });

    engine.register_fn("ordered_values", |map: OrderedMap| -> Array {
        map.into_values().collect()
    });

    engine.register_fn("ordered_entries", |map: OrderedMap| -> Array {
        map.into_iter()
            .map(|(k, v)| Dynamic::from(vec![Dynamic::from(ImmutableString::from(k)), v]))
            .collect()
    });

    engine.register_fn(
        "ordered_for_each",
        |ctx: NativeCallContext,
         map: OrderedMap,
         callback: FnPtr|
         -> Result<(), Box<EvalAltResult>> {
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
            let mut out = OrderedMap::new();
            for (k, v) in map {
                let key = ImmutableString::from(k.clone());
                let mapped: Dynamic = callback.call_within_context(&ctx, (key, v))?;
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
