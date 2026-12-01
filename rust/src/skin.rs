//! Skinned meshes posed on the CPU: a body's skinned mesh is rendered (and
//! casts its shadow) as a static mesh of its current skeleton pose.
//!
//! Like `MeshInstance3D.bake_mesh_from_current_skeleton_pose`, but the
//! mesh's arrays are read once (reading them stalls the GPU) and kept, and
//! the surface materials are kept too.

use godot::classes::mesh::{ArrayType, PrimitiveType};
use godot::classes::{ArrayMesh, Material, Mesh, MeshInstance3D, Skeleton3D};
use godot::prelude::*;

/// Arrays of a skinned mesh's surfaces read once.
pub struct SkinSource {
    surfaces: Vec<Surface>,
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
                Surface {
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
        Self { surfaces }
    }

    /// Static mesh of the pose given by the skin's bind transforms (bone's
    /// global pose times bind pose, see [`bind_transforms`]).
    pub fn pose(&self, binds: &[Transform3D]) -> Gd<ArrayMesh> {
        let mut mesh = ArrayMesh::new_gd();
        for surface in &self.surfaces {
            if surface.vertices.is_empty() || surface.weights.len() < surface.bones.len() {
                continue;
            }
            let n = surface.influences;
            let mut vertices = Vec::with_capacity(surface.vertices.len());
            let mut normals = Vec::with_capacity(surface.normals.len());
            let mut tangents = Vec::with_capacity(surface.tangents.len());
            for (v, vertex) in surface.vertices.iter().enumerate() {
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
                if let Some(normal) = surface.normals.get(v) {
                    normals.push((basis * *normal).try_normalized().unwrap_or(*normal));
                }
                if let Some(t) = surface.tangents.get(v * 4..v * 4 + 4) {
                    let tangent = basis * Vector3::new(t[0], t[1], t[2]);
                    let tangent = tangent.try_normalized().unwrap_or(tangent);
                    tangents.extend_from_slice(&[tangent.x, tangent.y, tangent.z, t[3]]);
                }
            }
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
