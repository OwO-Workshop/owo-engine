//! Immutable, read-only [`ScriptQueryView`] exposed to Rhai lifecycle hooks.
//!
//! Layer 2 (Game Core) constructs a [`ScriptQueryView`] snapshot from its POD
//! [`World`] before dispatching Layer 3 scripts. Only read-only accessors are
//! registered in Rhai, so scripts can never mutate world state directly.

use std::collections::BTreeMap;
use std::rc::Rc;

use owo_engine_math::{Angle, Fixed, FxVec3};
use owo_engine_sim::{SimDriver, SimHeader, World};
use rhai::{Array, Dynamic, Engine, EvalAltResult, Position};

use crate::WorldFixed;

/// Deterministic read-only value stored in a [`ScriptQueryView`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum QueryValue {
    /// Signed 64-bit integer.
    Int(i64),
    /// Boolean flag.
    Bool(bool),
    /// Q16.16 fixed-point scalar.
    Fixed(Fixed),
    /// Q48.16 world coordinate scalar.
    WorldFixed(WorldFixed),
    /// Binary Angle Measurement (`u32` BAM).
    Angle(Angle),
    /// 3D fixed-point vector.
    Vec3(FxVec3),
    /// UTF-8 text value.
    Text(String),
}

impl QueryValue {
    fn to_dynamic(&self) -> Dynamic {
        match self {
            Self::Int(v) => Dynamic::from(*v),
            Self::Bool(v) => Dynamic::from(*v),
            Self::Fixed(v) => Dynamic::from(*v),
            Self::WorldFixed(v) => Dynamic::from(*v),
            Self::Angle(v) => Dynamic::from(*v),
            Self::Vec3(v) => Dynamic::from(*v),
            Self::Text(v) => Dynamic::from(v.clone()),
        }
    }

    const fn type_name(&self) -> &'static str {
        match self {
            Self::Int(_) => "i64",
            Self::Bool(_) => "bool",
            Self::Fixed(_) => "Fixed",
            Self::WorldFixed(_) => "WorldFixed",
            Self::Angle(_) => "Angle",
            Self::Vec3(_) => "FxVec3",
            Self::Text(_) => "string",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct QuerySnapshot {
    tick: u64,
    world_seed: u64,
    map_hash: [u8; 32],
    state_hash: [u8; 32],
    chain_hash: [u8; 32],
    values: BTreeMap<String, QueryValue>,
    entities: BTreeMap<i64, BTreeMap<String, QueryValue>>,
}

/// Immutable read-only snapshot of simulation state exposed to Rhai scripts.
///
/// Backed by an immutable [`Rc`] snapshot with zero mutating methods, so
/// cloning into each script hook invocation is `O(1)` and scripts cannot
/// mutate the view or underlying [`World`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ScriptQueryView {
    inner: Rc<QuerySnapshot>,
}

impl ScriptQueryView {
    /// Starts building a [`ScriptQueryView`] from header metadata and hashes.
    #[must_use]
    pub fn builder(
        header: &SimHeader,
        state_hash: [u8; 32],
        chain_hash: [u8; 32],
    ) -> ScriptQueryViewBuilder {
        ScriptQueryViewBuilder {
            tick: header.tick_count,
            world_seed: header.world_seed,
            map_hash: header.map_hash,
            state_hash,
            chain_hash,
            values: BTreeMap::new(),
            entities: BTreeMap::new(),
        }
    }

    /// Builds a [`ScriptQueryView`] directly from a [`SimDriver`], letting
    /// Layer 2 populate game-specific read-only fields via `populate`.
    pub fn from_driver<W: World>(
        driver: &SimDriver<W>,
        populate: impl FnOnce(&W, &mut ScriptQueryViewBuilder),
    ) -> Self {
        let world = driver.world();
        let mut builder = Self::builder(world.header(), driver.state_hash(), driver.chain_hash());
        populate(world, &mut builder);
        builder.build()
    }

    /// Builds a [`ScriptQueryView`] from a standalone [`World`] (with zeroed
    /// `chain_hash`), letting Layer 2 populate game-specific read-only fields.
    pub fn from_world<W: World>(
        world: &W,
        populate: impl FnOnce(&W, &mut ScriptQueryViewBuilder),
    ) -> Self {
        let mut builder = Self::builder(world.header(), world.state_hash(), [0_u8; 32]);
        populate(world, &mut builder);
        builder.build()
    }

    /// Simulation tick count from [`SimHeader::tick_count`].
    #[must_use]
    pub fn tick(&self) -> u64 {
        self.inner.tick
    }

    /// Simulation world seed from [`SimHeader::world_seed`].
    #[must_use]
    pub fn world_seed(&self) -> u64 {
        self.inner.world_seed
    }

    /// Map content hash from [`SimHeader::map_hash`].
    #[must_use]
    pub fn map_hash(&self) -> [u8; 32] {
        self.inner.map_hash
    }

    /// Full POD world `blake3` hash captured at query construction.
    #[must_use]
    pub fn state_hash(&self) -> [u8; 32] {
        self.inner.state_hash
    }

    /// Running simulation `chain_hash` captured at query construction.
    #[must_use]
    pub fn chain_hash(&self) -> [u8; 32] {
        self.inner.chain_hash
    }

    /// Returns a read-only reference to a top-level query value by `key`.
    #[must_use]
    pub fn get(&self, key: &str) -> Option<&QueryValue> {
        self.inner.values.get(key)
    }

    /// Returns a read-only reference to an entity field by `(entity_id, field)`.
    #[must_use]
    pub fn entity_get(&self, entity_id: i64, field: &str) -> Option<&QueryValue> {
        self.inner
            .entities
            .get(&entity_id)
            .and_then(|fields| fields.get(field))
    }

    /// Number of entities exposed in this query snapshot.
    #[must_use]
    pub fn entity_count(&self) -> usize {
        self.inner.entities.len()
    }

    /// Iterates top-level keys in canonical `BTreeMap` order.
    pub fn keys(&self) -> impl Iterator<Item = &str> {
        self.inner.values.keys().map(String::as_str)
    }
}

/// Builder used by Layer 2 (Game Core) to construct an immutable [`ScriptQueryView`].
#[derive(Clone, Debug)]
pub struct ScriptQueryViewBuilder {
    tick: u64,
    world_seed: u64,
    map_hash: [u8; 32],
    state_hash: [u8; 32],
    chain_hash: [u8; 32],
    values: BTreeMap<String, QueryValue>,
    entities: BTreeMap<i64, BTreeMap<String, QueryValue>>,
}

impl ScriptQueryViewBuilder {
    /// Inserts a top-level `i64` query value.
    pub fn set_int(&mut self, key: impl Into<String>, value: i64) -> &mut Self {
        self.set_value(key, QueryValue::Int(value))
    }

    /// Inserts a top-level `bool` query value.
    pub fn set_bool(&mut self, key: impl Into<String>, value: bool) -> &mut Self {
        self.set_value(key, QueryValue::Bool(value))
    }

    /// Inserts a top-level [`Fixed`] query value.
    pub fn set_fixed(&mut self, key: impl Into<String>, value: Fixed) -> &mut Self {
        self.set_value(key, QueryValue::Fixed(value))
    }

    /// Inserts a top-level [`WorldFixed`] query value.
    pub fn set_world_fixed(&mut self, key: impl Into<String>, value: WorldFixed) -> &mut Self {
        self.set_value(key, QueryValue::WorldFixed(value))
    }

    /// Inserts a top-level [`Angle`] query value.
    pub fn set_angle(&mut self, key: impl Into<String>, value: Angle) -> &mut Self {
        self.set_value(key, QueryValue::Angle(value))
    }

    /// Inserts a top-level [`FxVec3`] query value.
    pub fn set_vec3(&mut self, key: impl Into<String>, value: FxVec3) -> &mut Self {
        self.set_value(key, QueryValue::Vec3(value))
    }

    /// Inserts a top-level UTF-8 text query value.
    pub fn set_text(&mut self, key: impl Into<String>, value: impl Into<String>) -> &mut Self {
        self.set_value(key, QueryValue::Text(value.into()))
    }

    /// Inserts an arbitrary typed [`QueryValue`] at top level.
    pub fn set_value(&mut self, key: impl Into<String>, value: QueryValue) -> &mut Self {
        self.values.insert(key.into(), value);
        self
    }

    /// Inserts a typed [`QueryValue`] for `entity_id` under `field`.
    pub fn set_entity_value(
        &mut self,
        entity_id: i64,
        field: impl Into<String>,
        value: QueryValue,
    ) -> &mut Self {
        self.entities
            .entry(entity_id)
            .or_default()
            .insert(field.into(), value);
        self
    }

    /// Freezes the builder into an immutable [`ScriptQueryView`].
    #[must_use]
    pub fn build(self) -> ScriptQueryView {
        ScriptQueryView {
            inner: Rc::new(QuerySnapshot {
                tick: self.tick,
                world_seed: self.world_seed,
                map_hash: self.map_hash,
                state_hash: self.state_hash,
                chain_hash: self.chain_hash,
                values: self.values,
                entities: self.entities,
            }),
        }
    }
}

fn not_found(name: String) -> Box<EvalAltResult> {
    EvalAltResult::ErrorPropertyNotFound(name, Position::NONE).into()
}

fn type_mismatch(expected: &str, actual: &str) -> Box<EvalAltResult> {
    EvalAltResult::ErrorMismatchDataType(expected.into(), actual.into(), Position::NONE).into()
}

fn arithmetic_err(msg: String) -> Box<EvalAltResult> {
    EvalAltResult::ErrorArithmetic(msg, Position::NONE).into()
}

/// Registers immutable read-only [`ScriptQueryView`] methods in Rhai.
pub(crate) fn register_query_view(engine: &mut Engine) {
    engine.register_type_with_name::<ScriptQueryView>("ScriptQueryView");

    engine.register_fn(
        "tick",
        |q: &mut ScriptQueryView| -> Result<i64, Box<EvalAltResult>> {
            i64::try_from(q.inner.tick)
                .map_err(|_| arithmetic_err(format!("tick {} exceeds i64::MAX", q.inner.tick)))
        },
    );
    engine.register_fn("world_seed", |q: &mut ScriptQueryView| -> i64 {
        i64::from_le_bytes(q.inner.world_seed.to_le_bytes())
    });
    engine.register_fn("has", |q: &mut ScriptQueryView, key: &str| -> bool {
        q.inner.values.contains_key(key)
    });
    engine.register_fn("keys", |q: &mut ScriptQueryView| -> Array {
        q.inner
            .values
            .keys()
            .map(|k| Dynamic::from(k.clone()))
            .collect()
    });
    engine.register_fn("get", |q: &mut ScriptQueryView, key: &str| -> Dynamic {
        q.inner
            .values
            .get(key)
            .map_or(Dynamic::UNIT, QueryValue::to_dynamic)
    });

    engine.register_fn(
        "get_int",
        |q: &mut ScriptQueryView, key: &str| -> Result<i64, Box<EvalAltResult>> {
            match q.inner.values.get(key) {
                Some(QueryValue::Int(v)) => Ok(*v),
                Some(other) => Err(type_mismatch("i64", other.type_name())),
                None => Err(not_found(key.to_owned())),
            }
        },
    );
    engine.register_fn(
        "get_bool",
        |q: &mut ScriptQueryView, key: &str| -> Result<bool, Box<EvalAltResult>> {
            match q.inner.values.get(key) {
                Some(QueryValue::Bool(v)) => Ok(*v),
                Some(other) => Err(type_mismatch("bool", other.type_name())),
                None => Err(not_found(key.to_owned())),
            }
        },
    );
    engine.register_fn(
        "get_fixed",
        |q: &mut ScriptQueryView, key: &str| -> Result<Fixed, Box<EvalAltResult>> {
            match q.inner.values.get(key) {
                Some(QueryValue::Fixed(v)) => Ok(*v),
                Some(other) => Err(type_mismatch("Fixed", other.type_name())),
                None => Err(not_found(key.to_owned())),
            }
        },
    );
    engine.register_fn(
        "get_world_fixed",
        |q: &mut ScriptQueryView, key: &str| -> Result<WorldFixed, Box<EvalAltResult>> {
            match q.inner.values.get(key) {
                Some(QueryValue::WorldFixed(v)) => Ok(*v),
                Some(other) => Err(type_mismatch("WorldFixed", other.type_name())),
                None => Err(not_found(key.to_owned())),
            }
        },
    );
    engine.register_fn(
        "get_angle",
        |q: &mut ScriptQueryView, key: &str| -> Result<Angle, Box<EvalAltResult>> {
            match q.inner.values.get(key) {
                Some(QueryValue::Angle(v)) => Ok(*v),
                Some(other) => Err(type_mismatch("Angle", other.type_name())),
                None => Err(not_found(key.to_owned())),
            }
        },
    );
    engine.register_fn(
        "get_vec3",
        |q: &mut ScriptQueryView, key: &str| -> Result<FxVec3, Box<EvalAltResult>> {
            match q.inner.values.get(key) {
                Some(QueryValue::Vec3(v)) => Ok(*v),
                Some(other) => Err(type_mismatch("FxVec3", other.type_name())),
                None => Err(not_found(key.to_owned())),
            }
        },
    );
    engine.register_fn(
        "get_text",
        |q: &mut ScriptQueryView, key: &str| -> Result<String, Box<EvalAltResult>> {
            match q.inner.values.get(key) {
                Some(QueryValue::Text(v)) => Ok(v.clone()),
                Some(other) => Err(type_mismatch("string", other.type_name())),
                None => Err(not_found(key.to_owned())),
            }
        },
    );

    engine.register_fn(
        "entity_count",
        |q: &mut ScriptQueryView| -> Result<i64, Box<EvalAltResult>> {
            i64::try_from(q.inner.entities.len())
                .map_err(|_| arithmetic_err("entity_count exceeds i64::MAX".into()))
        },
    );
    engine.register_fn("entity_ids", |q: &mut ScriptQueryView| -> Array {
        q.inner
            .entities
            .keys()
            .map(|id| Dynamic::from(*id))
            .collect()
    });
    engine.register_fn(
        "entity_has",
        |q: &mut ScriptQueryView, entity_id: i64, field: &str| -> bool {
            q.inner
                .entities
                .get(&entity_id)
                .is_some_and(|fields| fields.contains_key(field))
        },
    );
    engine.register_fn(
        "entity_get",
        |q: &mut ScriptQueryView, entity_id: i64, field: &str| -> Dynamic {
            q.entity_get(entity_id, field)
                .map_or(Dynamic::UNIT, QueryValue::to_dynamic)
        },
    );
    engine.register_fn(
        "entity_get_int",
        |q: &mut ScriptQueryView, entity_id: i64, field: &str| -> Result<i64, Box<EvalAltResult>> {
            match q.entity_get(entity_id, field) {
                Some(QueryValue::Int(v)) => Ok(*v),
                Some(other) => Err(type_mismatch("i64", other.type_name())),
                None => Err(not_found(format!("entity({entity_id}).{field}"))),
            }
        },
    );
    engine.register_fn(
        "entity_get_fixed",
        |q: &mut ScriptQueryView,
         entity_id: i64,
         field: &str|
         -> Result<Fixed, Box<EvalAltResult>> {
            match q.entity_get(entity_id, field) {
                Some(QueryValue::Fixed(v)) => Ok(*v),
                Some(other) => Err(type_mismatch("Fixed", other.type_name())),
                None => Err(not_found(format!("entity({entity_id}).{field}"))),
            }
        },
    );
    engine.register_fn(
        "entity_get_vec3",
        |q: &mut ScriptQueryView,
         entity_id: i64,
         field: &str|
         -> Result<FxVec3, Box<EvalAltResult>> {
            match q.entity_get(entity_id, field) {
                Some(QueryValue::Vec3(v)) => Ok(*v),
                Some(other) => Err(type_mismatch("FxVec3", other.type_name())),
                None => Err(not_found(format!("entity({entity_id}).{field}"))),
            }
        },
    );
}
