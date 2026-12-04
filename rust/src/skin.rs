//! Skinned meshes and blend shapes posed on the CPU: a body's skinned mesh
//! (or a mesh with blend shape weights) is rendered (and casts its shadow) as
//! a static mesh of its current skeleton pose / blend shape weights.
//!
//! Like `MeshInstance3D.bake_mesh_from_current_skeleton_pose`, but the
//! mesh's arrays are read once (reading them stalls the GPU) and kept, and
//! the surface materials are kept too. Blend shapes are mixed first, as the
//! renderer does: normalized mode `base * (1 - sum w) + sum w * shape`
//! (shapes are absolute), relative mode `base + sum w * shape`.

use godot::classes::mesh::{ArrayType, BlendShapeMode, PrimitiveType};
use godot::classes::{ArrayMesh, Material, Mesh, MeshInstance3D, Skeleton3D};
use godot::prelude::*;

/// Arrays of a skinned mesh's surfaces read once.
pub struct SkinSource {
    surfaces: Vec<Surface>,
    /// Blend shapes are offsets from the base (relative mode), not targets.
    relative: bool,
}

/// One blend shape of a surface.
struct Shape {
    vertices: Vec<Vector3>,
    normals: Vec<Vector3>,
    tangents: Vec<f32>,
}

struct Surface {
    primitive: PrimitiveType,
    arrays: VarArray,
    material: Option<Gd<Material>>,
    vertices: Vec<Vector3>,
    normals: Vec<Vector3>,
    /// 4 floats per vertex (xyz + binormal sign).
    tangents: Vec<f32>,
    bones: Vec<i32>,
    weights: Vec<f32>,
    /// Bones (and weights) per vertex: 4 or 8.
    influences: usize,
    /// Blend shapes, in the mesh's order.
    shapes: Vec<Shape>,
}

impl SkinSource {
    pub fn read(mesh: &Gd<Mesh>) -> Self {
        let array_mesh = mesh.clone().try_cast::<ArrayMesh>().ok();
        let surfaces = (0..mesh.get_surface_count())
            .map(|i| {
                let arrays = mesh.surface_get_arrays(i);
                let vertices =
                    packed::<PackedVector3Array>(&arrays, ArrayType::VERTEX).map_or(Vec::new(), |a| a.to_vec());
                let bones = packed::<PackedInt32Array>(&arrays, ArrayType::BONES).map_or(Vec::new(), |a| a.to_vec());
                let influences = if vertices.is_empty() {
                    4
                } else {
                    (bones.len() / vertices.len()).max(1)
                };
                let shapes = mesh
                    .surface_get_blend_shape_arrays(i)
                    .iter_shared()
                    .map(|shape| Shape {
                        vertices: packed::<PackedVector3Array>(&shape, ArrayType::VERTEX)
                            .map_or(Vec::new(), |a| a.to_vec()),
                        normals: packed::<PackedVector3Array>(&shape, ArrayType::NORMAL)
                            .map_or(Vec::new(), |a| a.to_vec()),
                        tangents: packed::<PackedFloat32Array>(&shape, ArrayType::TANGENT)
                            .map_or(Vec::new(), |a| a.to_vec()),
                    })
                    .collect();
                Surface {
                    shapes,
                    primitive: array_mesh
                        .as_ref()
                        .map_or(PrimitiveType::TRIANGLES, |m| m.surface_get_primitive_type(i)),
                    material: mesh.surface_get_material(i),
                    normals: packed::<PackedVector3Array>(&arrays, ArrayType::NORMAL)
                        .map_or(Vec::new(), |a| a.to_vec()),
                    tangents: packed::<PackedFloat32Array>(&arrays, ArrayType::TANGENT)
                        .map_or(Vec::new(), |a| a.to_vec()),
                    weights: packed::<PackedFloat32Array>(&arrays, ArrayType::WEIGHTS)
                        .map_or(Vec::new(), |a| a.to_vec()),
                    vertices,
                    bones,
                    influences,
                    arrays,
                }
            })
            .collect();
        let relative = array_mesh
            .as_ref()
            .is_some_and(|m| m.get_blend_shape_mode() == BlendShapeMode::RELATIVE);
        Self { surfaces, relative }
    }

    /// The surface's vertices, normals and tangents with the blend shape
    /// weights applied (the base arrays when all weights are 0).
    fn blended(&self, surface: &Surface, weights: &[f32]) -> (Vec<Vector3>, Vec<Vector3>, Vec<f32>) {
        let active: Vec<(f32, &Shape)> = weights
            .iter()
            .zip(&surface.shapes)
            .filter(|(w, _)| **w != 0.)
            .map(|(w, shape)| (*w, shape))
            .collect();
        if active.is_empty() {
            return (
                surface.vertices.clone(),
                surface.normals.clone(),
                surface.tangents.clone(),
            );
        }
        let base_weight = if self.relative {
            1.
        } else {
            1. - active.iter().map(|(w, _)| w).sum::<f32>()
        };
        let mix3 = |base: &[Vector3], pick: fn(&Shape) -> &Vec<Vector3>| -> Vec<Vector3> {
            base.iter()
                .enumerate()
                .map(|(i, b)| {
                    active.iter().fold(*b * base_weight, |acc, (w, shape)| {
                        acc + pick(shape)
                            .get(i)
                            .copied()
                            .unwrap_or(if self.relative { Vector3::ZERO } else { *b })
                            * *w
                    })
                })
                .collect()
        };
        let vertices = mix3(&surface.vertices, |s| &s.vertices);
        let normals = mix3(&surface.normals, |s| &s.normals)
            .into_iter()
            .zip(&surface.normals)
            .map(|(n, base)| n.try_normalized().unwrap_or(*base))
            .collect();
        let tangents = surface
            .tangents
            .iter()
            .enumerate()
            .map(|(i, b)| {
                if i % 4 == 3 {
                    return *b; // binormal sign
                }
                active.iter().fold(*b * base_weight, |acc, (w, shape)| {
                    acc + shape
                        .tangents
                        .get(i)
                        .copied()
                        .unwrap_or(if self.relative { 0. } else { *b })
                        * *w
                })
            })
            .collect();
        (vertices, normals, tangents)
    }

    /// Static mesh of the pose given by the skin's bind transforms (bone's
    /// global pose times bind pose, see [`bind_transforms`]; None: not
    /// skinned) and blend shape weights (in the mesh's order).
    pub fn pose(&self, binds: Option<&[Transform3D]>, blend_weights: &[f32]) -> Gd<ArrayMesh> {
        let mut mesh = ArrayMesh::new_gd();
        for surface in &self.surfaces {
            if surface.vertices.is_empty() || surface.weights.len() < surface.bones.len() {
                continue;
            }
            let (base_vertices, base_normals, base_tangents) = self.blended(surface, blend_weights);
            let n = surface.influences;
            let (vertices, normals, tangents) = match binds {
                Some(binds) if !surface.bones.is_empty() => {
                    skin_surface(surface, n, binds, &base_vertices, &base_normals, &base_tangents)
                }
                _ => (base_vertices, base_normals, base_tangents),
            };
            let mut arrays = surface.arrays.duplicate_shallow();
            arrays.set(
                ArrayType::VERTEX.ord() as usize,
                &PackedVector3Array::from(vertices).to_variant(),
            );
            if !normals.is_empty() {
                arrays.set(
                    ArrayType::NORMAL.ord() as usize,
                    &PackedVector3Array::from(normals).to_variant(),
                );
            }
            if !tangents.is_empty() {
                arrays.set(
                    ArrayType::TANGENT.ord() as usize,
                    &PackedFloat32Array::from(tangents).to_variant(),
                );
            }
            arrays.set(ArrayType::BONES.ord() as usize, &Variant::nil());
            arrays.set(ArrayType::WEIGHTS.ord() as usize, &Variant::nil());
            mesh.add_surface_from_arrays(surface.primitive, &arrays);
            if let Some(material) = &surface.material {
                let index = mesh.get_surface_count() - 1;
                mesh.surface_set_material(index, material);
            }
        }
        mesh
    }
}

/// A surface's (blended) vertices, normals and tangents posed by the bind
/// transforms.
fn skin_surface(
    surface: &Surface,
    n: usize,
    binds: &[Transform3D],
    source_vertices: &[Vector3],
    source_normals: &[Vector3],
    source_tangents: &[f32],
) -> (Vec<Vector3>, Vec<Vector3>, Vec<f32>) {
    let mut vertices = Vec::with_capacity(source_vertices.len());
    let mut normals = Vec::with_capacity(source_normals.len());
    let mut tangents = Vec::with_capacity(source_tangents.len());
    for (v, vertex) in source_vertices.iter().enumerate() {
        // weighted sum of the bind transforms
        let mut basis = Basis::from_cols(Vector3::ZERO, Vector3::ZERO, Vector3::ZERO);
        let mut origin = Vector3::ZERO;
        for j in v * n..(v + 1) * n {
            let weight = surface.weights.get(j).copied().unwrap_or(0.);
            if weight == 0. {
                continue;
            }
            let bone = surface.bones.get(j).copied().unwrap_or(-1);
            let Some(bind) = usize::try_from(bone).ok().and_then(|b| binds.get(b)) else {
                continue;
            };
            basis = Basis::from_cols(
                basis.col_a() + bind.basis.col_a() * weight,
                basis.col_b() + bind.basis.col_b() * weight,
                basis.col_c() + bind.basis.col_c() * weight,
            );
            origin += bind.origin * weight;
        }
        vertices.push(basis * *vertex + origin);
        if let Some(normal) = source_normals.get(v) {
            normals.push((basis * *normal).try_normalized().unwrap_or(*normal));
        }
        if let Some(t) = source_tangents.get(v * 4..v * 4 + 4) {
            let tangent = basis * Vector3::new(t[0], t[1], t[2]);
            let tangent = tangent.try_normalized().unwrap_or(tangent);
            tangents.extend_from_slice(&[tangent.x, tangent.y, tangent.z, t[3]]);
        }
    }
    (vertices, normals, tangents)
}

fn packed<T: FromGodot>(arrays: &VarArray, array: ArrayType) -> Option<T> {
    arrays
        .get(array.ord() as usize)
        .and_then(|value| value.try_to::<T>().ok())
}

/// Which bones of its skeleton a skinned mesh instance is bound to, read
/// once (when the body is scanned).
pub struct SkinBinding {
    skeleton: Gd<Skeleton3D>,
    /// Bone and bind pose by bind index (bone -1 = not found).
    binds: Vec<(i32, Transform3D)>,
}

impl SkinBinding {
    /// None if the instance isn't skinned.
    pub fn of(instance: &Gd<MeshInstance3D>) -> Option<Self> {
        let skin = instance.get_skin()?;
        let path = instance.get_skeleton_path();
        if path.is_empty() {
            return None;
        }
        let skeleton = instance.get_node_or_null(&path)?.try_cast::<Skeleton3D>().ok()?;
        let binds = (0..skin.get_bind_count())
            .map(|i| {
                let mut bone = skin.get_bind_bone(i);
                if bone < 0 {
                    bone = skeleton.find_bone(&skin.get_bind_name(i).to_string());
                }
                (bone, skin.get_bind_pose(i))
            })
            .collect();
        Some(Self { skeleton, binds })
    }

    /// Current global poses of the bound bones, by bind index (cheap: one
    /// engine call per bind).
    pub fn bone_poses(&self) -> Vec<Transform3D> {
        if !self.skeleton.is_instance_valid() {
            return Vec::new();
        }
        self.binds
            .iter()
            .map(|(bone, _)| {
                if *bone >= 0 {
                    self.skeleton.get_bone_global_pose(*bone)
                } else {
                    Transform3D::IDENTITY
                }
            })
            .collect()
    }

    /// Bind transforms (bone's global pose times bind pose) of given bone
    /// poses, see [`SkinSource::pose`].
    pub fn bind_transforms(&self, bone_poses: &[Transform3D]) -> Vec<Transform3D> {
        self.binds
            .iter()
            .zip(bone_poses)
            .map(|((_, bind), pose)| *pose * *bind)
            .collect()
    }
}
