//! Zero-float, zero-`i128` deterministic Static Integer BVH builder for `.lpak` `SIM` sections.

use crate::schema::{SimBvhNode, SimColliderTri};

const LEAF_MAX_TRIS: usize = 4;

/// Build a deterministic Static Integer BVH over `tris` in place, returning the flat node array.
///
/// Reorders `tris` into leaf-contiguous order using pure integer midpoint splits (longest AABB axis,
/// deterministic index tie-breaking). Zero floats, zero `i128`, byte-identical across targets.
pub fn build_static_bvh(tris: &mut [SimColliderTri]) -> Vec<SimBvhNode> {
    if tris.is_empty() {
        return Vec::new();
    }
    let mut nodes = Vec::with_capacity(tris.len().saturating_mul(2));
    nodes.push(SimBvhNode {
        min: [0; 3],
        max: [0; 3],
        left_or_first: 0,
        count: 0,
    });
    build_node(&mut nodes, 0, tris, 0, tris.len());
    nodes
}

fn compute_bounds(tris: &[SimColliderTri]) -> ([i32; 3], [i32; 3]) {
    let mut min = [i32::MAX; 3];
    let mut max = [i32::MIN; 3];
    for tri in tris {
        for v in [tri.a, tri.b, tri.c] {
            for axis in 0..3 {
                if v[axis] < min[axis] {
                    min[axis] = v[axis];
                }
                if v[axis] > max[axis] {
                    max[axis] = v[axis];
                }
            }
        }
    }
    (min, max)
}

#[inline]
fn tri_centroid_x3(tri: &SimColliderTri, axis: usize) -> i64 {
    i64::from(tri.a[axis]) + i64::from(tri.b[axis]) + i64::from(tri.c[axis])
}

fn build_node(
    nodes: &mut Vec<SimBvhNode>,
    node_idx: usize,
    all_tris: &mut [SimColliderTri],
    start: usize,
    count: usize,
) {
    let slice = &mut all_tris[start..start + count];
    let (min, max) = compute_bounds(slice);

    if count <= LEAF_MAX_TRIS {
        slice.sort_by(|a, b| {
            a.a.cmp(&b.a)
                .then_with(|| a.b.cmp(&b.b))
                .then_with(|| a.c.cmp(&b.c))
                .then_with(|| a.surface_tag.cmp(&b.surface_tag))
        });
        nodes[node_idx] = SimBvhNode {
            min,
            max,
            left_or_first: u32::try_from(start).unwrap_or(u32::MAX),
            count: u32::try_from(count).unwrap_or(u32::MAX),
        };
        return;
    }

    // Choose longest axis with deterministic tie-breaking (X -> Y -> Z).
    let ext = [
        i64::from(max[0]) - i64::from(min[0]),
        i64::from(max[1]) - i64::from(min[1]),
        i64::from(max[2]) - i64::from(min[2]),
    ];
    let axis = if ext[0] >= ext[1] && ext[0] >= ext[2] {
        0
    } else if ext[1] >= ext[2] {
        1
    } else {
        2
    };

    // Deterministic median split by integer 3x centroid (exact without division).
    slice.sort_by(|a, b| {
        tri_centroid_x3(a, axis)
            .cmp(&tri_centroid_x3(b, axis))
            .then_with(|| a.a.cmp(&b.a))
            .then_with(|| a.b.cmp(&b.b))
            .then_with(|| a.c.cmp(&b.c))
            .then_with(|| a.surface_tag.cmp(&b.surface_tag))
    });
    let mid = count / 2;

    let left_idx = nodes.len();
    nodes.push(SimBvhNode {
        min: [0; 3],
        max: [0; 3],
        left_or_first: 0,
        count: 0,
    });
    nodes.push(SimBvhNode {
        min: [0; 3],
        max: [0; 3],
        left_or_first: 0,
        count: 0,
    });

    nodes[node_idx] = SimBvhNode {
        min,
        max,
        left_or_first: u32::try_from(left_idx).unwrap_or(u32::MAX),
        count: 0,
    };

    build_node(nodes, left_idx, all_tris, start, mid);
    build_node(nodes, left_idx + 1, all_tris, start + mid, count - mid);
}
