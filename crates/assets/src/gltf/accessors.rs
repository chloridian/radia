use std::{io, path::Path};

use glam::Vec3;

use super::{
    AccessorProblem, Attribute, GltfError, Limit, PrimitiveProblem,
    document::{self, Accessor, Document},
};
use crate::model::{MAX_INDICES, MAX_VERTICES, Mesh, Primitive};

const MODE_TRIANGLES: u32 = 4;
const UNSIGNED_BYTE: u32 = 5121;
const UNSIGNED_SHORT: u32 = 5123;
const UNSIGNED_INT: u32 = 5125;
const FLOAT: u32 = 5126;
const FLOAT_SIZE: usize = 4;
const VERTEX_ALIGNMENT: usize = 4;
const MIN_STRIDE: usize = 4;
const MAX_STRIDE: usize = 252;

pub(super) struct CheckedPrimitive {
    positions: usize,
    normals: usize,
    tangents: usize,
    uvs: usize,
    indices: usize,
    index_kind: IndexKind,
    vertex_count: usize,
    index_count: usize,
    material: Option<usize>,
}

#[derive(Clone, Copy)]
enum IndexKind {
    U8,
    U16,
    U32,
}

impl IndexKind {
    fn from_component_type(component_type: u32) -> Option<Self> {
        match component_type {
            UNSIGNED_BYTE => Some(Self::U8),
            UNSIGNED_SHORT => Some(Self::U16),
            UNSIGNED_INT => Some(Self::U32),
            _ => None,
        }
    }

    fn size(self) -> usize {
        match self {
            Self::U8 => 1,
            Self::U16 => 2,
            Self::U32 => 4,
        }
    }

    fn restart(self) -> u32 {
        match self {
            Self::U8 => u8::MAX.into(),
            Self::U16 => u16::MAX.into(),
            Self::U32 => u32::MAX,
        }
    }

    fn read(self, bytes: &[u8]) -> Option<u32> {
        match self {
            Self::U8 => bytes.first().copied().map(u32::from),
            Self::U16 => bytes.try_into().ok().map(u16::from_le_bytes).map(u32::from),
            Self::U32 => bytes.try_into().ok().map(u32::from_le_bytes),
        }
    }
}

#[derive(Clone, Copy)]
struct Site<'a> {
    path: &'a Path,
    mesh: usize,
    primitive: usize,
}

impl Site<'_> {
    fn primitive(self, problem: PrimitiveProblem) -> GltfError {
        GltfError::Primitive {
            path: self.path.to_owned(),
            mesh: self.mesh,
            primitive: self.primitive,
            problem,
        }
    }

    fn accessor(self, index: usize, problem: AccessorProblem) -> GltfError {
        GltfError::Accessor { path: self.path.to_owned(), index, problem }
    }

    fn limit(self, limit: Limit) -> GltfError {
        GltfError::Limit { path: self.path.to_owned(), limit }
    }

    fn out_of_memory(self) -> GltfError {
        GltfError::Io {
            path: self.path.to_owned(),
            source: io::Error::from(io::ErrorKind::OutOfMemory),
        }
    }
}

struct Range<'a> {
    view: &'a [u8],
    offset: usize,
    stride: usize,
    element: usize,
    count: usize,
}

impl<'a> Range<'a> {
    fn element(&self, index: usize) -> Option<&'a [u8]> {
        let start = index.checked_mul(self.stride)?.checked_add(self.offset)?;
        let end = start.checked_add(self.element)?;
        self.view.get(start..end)
    }
}

pub(super) fn check_primitives(
    path: &Path,
    document: &Document,
) -> Result<Vec<Vec<CheckedPrimitive>>, GltfError> {
    let mut vertices = 0_usize;
    let mut indices = 0_usize;
    let mut meshes = Vec::with_capacity(document.meshes.len());
    for (mesh, source) in document.meshes.iter().enumerate() {
        let mut primitives = Vec::with_capacity(source.primitives.len());
        for (primitive, source) in source.primitives.iter().enumerate() {
            let site = Site { path, mesh, primitive };
            let checked = check_primitive(site, document, source)?;
            vertices = vertices
                .checked_add(checked.vertex_count)
                .filter(|&total| total <= MAX_VERTICES)
                .ok_or_else(|| site.limit(Limit::Vertices))?;
            indices = indices
                .checked_add(checked.index_count)
                .filter(|&total| total <= MAX_INDICES)
                .ok_or_else(|| site.limit(Limit::Indices))?;
            primitives.push(checked);
        }
        meshes.push(primitives);
    }
    Ok(meshes)
}

pub(super) fn decode_meshes(
    path: &Path,
    document: &Document,
    checked: Vec<Vec<CheckedPrimitive>>,
    buffers: &[Vec<u8>],
) -> Result<Vec<Mesh>, GltfError> {
    let mut meshes = Vec::with_capacity(checked.len());
    for (mesh, (source, checked)) in document.meshes.iter().zip(checked).enumerate() {
        let mut bounds: Option<(Vec3, Vec3)> = None;
        let mut primitives = Vec::with_capacity(checked.len());
        for (primitive, checked) in checked.into_iter().enumerate() {
            let site = Site { path, mesh, primitive };
            let decoded = decode_primitive(site, document, buffers, &checked)?;
            for &position in &decoded.positions {
                let position = Vec3::from_array(position);
                bounds = Some(match bounds {
                    Some((min, max)) => (min.min(position), max.max(position)),
                    None => (position, position),
                });
            }
            primitives.push(decoded);
        }
        let (min, max) = bounds.unwrap_or((Vec3::ZERO, Vec3::ZERO));
        meshes.push(Mesh {
            name: source.name.clone(),
            primitives,
            min: min.to_array(),
            max: max.to_array(),
        });
    }
    Ok(meshes)
}

fn check_primitive(
    site: Site,
    document: &Document,
    primitive: &document::Primitive,
) -> Result<CheckedPrimitive, GltfError> {
    if primitive.mode.is_some_and(|mode| mode != MODE_TRIANGLES) {
        return Err(site.primitive(PrimitiveProblem::NotTriangles));
    }
    let positions = attribute_index(site, primitive, Attribute::Position, "POSITION")?;
    let normals = attribute_index(site, primitive, Attribute::Normal, "NORMAL")?;
    let tangents = attribute_index(site, primitive, Attribute::Tangent, "TANGENT")?;
    let uvs = attribute_index(site, primitive, Attribute::TexCoord0, "TEXCOORD_0")?;
    let vertex_count = check_floats(site, document, positions, "VEC3")?;
    let counts = [
        check_floats(site, document, normals, "VEC3")?,
        check_floats(site, document, tangents, "VEC4")?,
        check_floats(site, document, uvs, "VEC2")?,
    ];
    if counts.iter().any(|&count| count != vertex_count) {
        return Err(site.primitive(PrimitiveProblem::CountMismatch));
    }
    let Some(indices) = primitive.indices else {
        return Err(site.primitive(PrimitiveProblem::NoIndices));
    };
    let (index_kind, index_count) = check_indices(site, document, indices)?;
    if primitive.material.is_some_and(|material| material >= document.materials.len()) {
        return Err(site.primitive(PrimitiveProblem::BadMaterial));
    }
    Ok(CheckedPrimitive {
        positions,
        normals,
        tangents,
        uvs,
        indices,
        index_kind,
        vertex_count,
        index_count,
        material: primitive.material,
    })
}

fn attribute_index(
    site: Site,
    primitive: &document::Primitive,
    attribute: Attribute,
    name: &str,
) -> Result<usize, GltfError> {
    primitive
        .attributes
        .get(name)
        .copied()
        .ok_or_else(|| site.primitive(PrimitiveProblem::MissingAttribute(attribute)))
}

fn check_floats(
    site: Site,
    document: &Document,
    index: usize,
    kind: &str,
) -> Result<usize, GltfError> {
    let accessor = check_accessor(site, document, index)?;
    if accessor.component_type != FLOAT || accessor.kind != kind {
        return Err(site.accessor(index, AccessorProblem::WrongType));
    }
    if accessor.count == 0 {
        return Err(site.accessor(index, AccessorProblem::Empty));
    }
    Ok(accessor.count)
}

fn check_indices(
    site: Site,
    document: &Document,
    index: usize,
) -> Result<(IndexKind, usize), GltfError> {
    let accessor = check_accessor(site, document, index)?;
    let kind = IndexKind::from_component_type(accessor.component_type)
        .filter(|_| accessor.kind == "SCALAR")
        .ok_or_else(|| site.accessor(index, AccessorProblem::WrongType))?;
    if accessor.count == 0 || !accessor.count.is_multiple_of(3) {
        return Err(site.primitive(PrimitiveProblem::IndexCount));
    }
    let view = accessor
        .buffer_view
        .and_then(|view| document.buffer_views.get(view))
        .ok_or_else(|| site.accessor(index, AccessorProblem::BadView))?;
    if view.byte_stride.is_some() {
        return Err(site.primitive(PrimitiveProblem::StridedIndices));
    }
    Ok((kind, accessor.count))
}

fn check_accessor<'a>(
    site: Site,
    document: &'a Document,
    index: usize,
) -> Result<&'a Accessor, GltfError> {
    let problem = |problem| site.accessor(index, problem);
    let accessor =
        document.accessors.get(index).ok_or_else(|| problem(AccessorProblem::OutOfRange))?;
    if accessor.sparse.is_some() {
        return Err(problem(AccessorProblem::Sparse));
    }
    if accessor.normalized {
        return Err(problem(AccessorProblem::Normalized));
    }
    if accessor.buffer_view.is_none() {
        return Err(problem(AccessorProblem::NoBufferView));
    }
    Ok(accessor)
}

fn decode_primitive(
    site: Site,
    document: &Document,
    buffers: &[Vec<u8>],
    checked: &CheckedPrimitive,
) -> Result<Primitive, GltfError> {
    let float_range = |index, components| {
        range(document, buffers, index, FLOAT_SIZE, components, VERTEX_ALIGNMENT)
            .map_err(|problem| site.accessor(index, problem))
    };
    let positions = float_range(checked.positions, 3)?;
    let normals = float_range(checked.normals, 3)?;
    let tangents = float_range(checked.tangents, 4)?;
    let uvs = float_range(checked.uvs, 2)?;
    let size = checked.index_kind.size();
    let indices = range(document, buffers, checked.indices, size, 1, size)
        .map_err(|problem| site.accessor(checked.indices, problem))?;
    let positions = decode_floats(site, checked.positions, &positions)?;
    let normals = decode_floats(site, checked.normals, &normals)?;
    let tangents: Vec<[f32; 4]> = decode_floats(site, checked.tangents, &tangents)?;
    if tangents.iter().any(|&[_, _, _, sign]| sign != 1.0 && sign != -1.0) {
        return Err(site.primitive(PrimitiveProblem::TangentSign));
    }
    let uvs = decode_floats(site, checked.uvs, &uvs)?;
    let indices = decode_indices(site, checked, &indices)?;
    Ok(Primitive { positions, normals, tangents, uvs, indices, material: checked.material })
}

fn range<'a>(
    document: &Document,
    buffers: &'a [Vec<u8>],
    index: usize,
    size: usize,
    components: usize,
    alignment: usize,
) -> Result<Range<'a>, AccessorProblem> {
    let accessor = document.accessors.get(index).ok_or(AccessorProblem::OutOfRange)?;
    let view = accessor
        .buffer_view
        .and_then(|view| document.buffer_views.get(view))
        .ok_or(AccessorProblem::BadView)?;
    let buffer = buffers.get(view.buffer).ok_or(AccessorProblem::BadView)?;
    let view_bytes = view
        .byte_offset
        .checked_add(view.byte_length)
        .and_then(|end| buffer.get(view.byte_offset..end))
        .ok_or(AccessorProblem::ViewOutsideBuffer)?;
    let element = size.checked_mul(components).ok_or(AccessorProblem::BadStride)?;
    let stride = match view.byte_stride {
        None => element,
        Some(stride)
            if (MIN_STRIDE..=MAX_STRIDE).contains(&stride)
                && stride.is_multiple_of(VERTEX_ALIGNMENT)
                && stride >= element =>
        {
            stride
        }
        Some(_) => return Err(AccessorProblem::BadStride),
    };
    let aligned = view
        .byte_offset
        .checked_add(accessor.byte_offset)
        .is_some_and(|start| start.is_multiple_of(alignment))
        && accessor.byte_offset.is_multiple_of(alignment)
        && stride.is_multiple_of(alignment);
    if !aligned {
        return Err(AccessorProblem::Misaligned);
    }
    let end = accessor
        .count
        .checked_sub(1)
        .and_then(|last| last.checked_mul(stride))
        .and_then(|last| last.checked_add(accessor.byte_offset))
        .and_then(|last| last.checked_add(element))
        .ok_or(AccessorProblem::OutsideView)?;
    if end > view.byte_length {
        return Err(AccessorProblem::OutsideView);
    }
    Ok(Range {
        view: view_bytes,
        offset: accessor.byte_offset,
        stride,
        element,
        count: accessor.count,
    })
}

fn decode_floats<const N: usize>(
    site: Site,
    index: usize,
    range: &Range,
) -> Result<Vec<[f32; N]>, GltfError> {
    let mut values = Vec::new();
    values.try_reserve_exact(range.count).map_err(|_| site.out_of_memory())?;
    for element in 0..range.count {
        let bytes = range
            .element(element)
            .ok_or_else(|| site.accessor(index, AccessorProblem::OutsideView))?;
        let mut value = [0.0; N];
        let floats: &[[u8; FLOAT_SIZE]; N] = bytes
            .as_chunks()
            .0
            .try_into()
            .map_err(|_| site.accessor(index, AccessorProblem::OutsideView))?;
        for (component, &float) in value.iter_mut().zip(floats) {
            let float = f32::from_le_bytes(float);
            if !float.is_finite() {
                return Err(site.accessor(index, AccessorProblem::NotFinite));
            }
            *component = float;
        }
        values.push(value);
    }
    Ok(values)
}

fn decode_indices(
    site: Site,
    checked: &CheckedPrimitive,
    range: &Range,
) -> Result<Vec<u32>, GltfError> {
    let kind = checked.index_kind;
    let mut indices = Vec::new();
    indices.try_reserve_exact(range.count).map_err(|_| site.out_of_memory())?;
    for element in 0..range.count {
        let index = range
            .element(element)
            .and_then(|bytes| kind.read(bytes))
            .ok_or_else(|| site.accessor(checked.indices, AccessorProblem::OutsideView))?;
        if index == kind.restart() {
            return Err(site.primitive(PrimitiveProblem::RestartIndex));
        }
        if !usize::try_from(index).is_ok_and(|index| index < checked.vertex_count) {
            return Err(site.primitive(PrimitiveProblem::IndexOutOfRange));
        }
        indices.push(index);
    }
    Ok(indices)
}
