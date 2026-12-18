//! Shader modules from an application's SPIR-V.

use std::ffi::CString;
use std::sync::{Arc, Weak};

use ash::vk;
use emblema_hal::{Error, Result};

use crate::owner::DeviceOwner;
use crate::resource::backend_err;
use crate::VulkanContext;

/// Which stage a shader is for.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ShaderStage {
    Vertex,
    Fragment,
}

impl ShaderStage {
    /// SPIR-V's execution model for this stage.
    const fn execution_model(self) -> u32 {
        match self {
            Self::Vertex => 0,
            Self::Fragment => 4,
        }
    }
}

/// A shader module, destroyed when the last to share it lets go: the
/// [`Shader`], a program made from it, or a job building one of that
/// program's pipelines.
#[derive(Debug)]
pub(crate) struct Module {
    pub(crate) module: vk::ShaderModule,
    device: Weak<DeviceOwner>,
}

impl Drop for Module {
    fn drop(&mut self) {
        // With no device left there is nothing to destroy it through.
        if let Some(owner) = self.device.upgrade() {
            // SAFETY: no build is using it, since one holds it, and a
            // pipeline keeps nothing of a module once it is built.
            unsafe { owner.device.destroy_shader_module(self.module, None) };
        }
    }
}

/// One stage's module and the entry point in it.
///
/// Released with [`VulkanContext::gpu_destroy_shader`], at any time: a
/// program made from it keeps what it needs.
#[derive(Debug)]
pub struct Shader {
    pub(crate) module: Arc<Module>,
    pub(crate) stage: ShaderStage,
    pub(crate) entry: CString,
    /// What it samples from set 0, as the module declares it.
    pub(crate) samplers: Samplers,
    /// The device that made it; see `crate::generation`.
    pub(crate) generation: crate::generation::Tag,
}

impl Shader {
    /// The stage it was made for.
    pub fn stage(&self) -> ShaderStage {
        self.stage
    }
}

const SPIRV_MAGIC: u32 = 0x0723_0203;
const OP_LINE: u32 = 8;
const OP_ENTRY_POINT: u32 = 15;
const OP_TYPE_IMAGE: u32 = 25;
const OP_TYPE_SAMPLED_IMAGE: u32 = 27;
const OP_TYPE_ARRAY: u32 = 28;
const OP_TYPE_RUNTIME_ARRAY: u32 = 29;
const OP_TYPE_POINTER: u32 = 32;
const OP_FUNCTION: u32 = 54;
const OP_FUNCTION_END: u32 = 56;
const OP_VARIABLE: u32 = 59;
const OP_DECORATE: u32 = 71;
const OP_GROUP_DECORATE: u32 = 74;
const DECORATION_BINDING: u32 = 33;
const DECORATION_DESCRIPTOR_SET: u32 = 34;
const STORAGE_UNIFORM_CONSTANT: u32 = 0;
const DIM_2D: u32 = 1;
const DIM_CUBE: u32 = 3;
/// The header's five words: magic, version, generator, bound, schema.
const HEADER_WORDS: usize = 5;

/// What is wrong with `words` as a module holding `entry` for `stage`, if
/// anything a walk of its instructions can tell.
///
/// Not a validator. It checks what would otherwise send the driver off the
/// end of the buffer or into a module with no such entry point: the magic,
/// that every instruction's length keeps the walk inside the words, and that
/// an `OpEntryPoint` of this stage and name exists. A driver's shader
/// compiler is given application bytes here, and several crash on a
/// malformed module where they ought to refuse it.
pub(crate) fn check_spirv(words: &[u32], stage: ShaderStage, entry: &str) -> Result<()> {
    if words.len() <= HEADER_WORDS || words[0] != SPIRV_MAGIC {
        return Err(Error::Unsupported(
            "a shader that is not SPIR-V: no header, or the wrong magic number",
        ));
    }
    let mut at = HEADER_WORDS;
    let mut found = false;
    while at < words.len() {
        let count = (words[at] >> 16) as usize;
        let opcode = words[at] & 0xffff;
        // A count of zero would never advance, and one past the end would
        // read outside the module.
        if count == 0 || at + count > words.len() {
            return Err(Error::Unsupported(
                "a truncated or malformed SPIR-V module: an instruction runs past its end",
            ));
        }
        // OpEntryPoint: execution model, id, then the name as a
        // NUL-terminated string packed into words.
        if opcode == OP_ENTRY_POINT && count > 3 && words[at + 1] == stage.execution_model() {
            let bytes: Vec<u8> = words[at + 3..at + count]
                .iter()
                .flat_map(|w| w.to_le_bytes())
                .take_while(|b| *b != 0)
                .collect();
            found |= bytes == entry.as_bytes();
        }
        at += count;
    }
    if found {
        Ok(())
    } else {
        Err(Error::Unsupported(
            "a SPIR-V module with no entry point of this stage and name",
        ))
    }
}

/// The kind of image view a combined sampler in a shader reads: what a
/// texture bound to it has to be sampled through.
///
/// Vulkan leaves a draw undefined when a view's type is not the one the
/// shader's sampler declares (`VUID-vkCmdDraw-viewType-07752`): a texture of
/// layers bound to a `sampler2D`, or a cube to a `sampler2DArray`. So it is
/// read from the module and checked when the texture is bound.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) enum SampledShape {
    /// `sampler2D`: a 2D texture of one layer.
    Flat,
    /// `sampler2DArray`: a texture of layers.
    Array,
    /// `samplerCube`.
    Cube,
    /// Anything else -- 1D, 3D, a cube array, a multisampled image --
    /// which no texture here is sampled as.
    Other,
}

/// What a stage samples; see [`samplers`].
#[derive(Debug, Clone, Default)]
pub(crate) struct Samplers {
    /// The shape of each combined sampler it reads, by binding.
    pub(crate) shapes: Vec<(u32, SampledShape)>,
    /// The bindings it reads an image or a sampler at, of whatever kind:
    /// those of `shapes`, and those whose shape could not be told.
    pub(crate) read: Vec<u32>,
}

/// What the entry point samples: the bindings it reads, and the shape of
/// each combined sampler in descriptor set 0 that the entry
/// point `entry` of `stage` reads, by binding, in a module that
/// [`check_spirv`] has walked. An array of samplers counts as its element.
///
/// Only a sampler the entry point's code names counts: one its function, or
/// a function it calls, refers to. A sampler declared and never read is
/// left out, as is one only another entry point reads, since Vulkan asks
/// that a view match its sampler only where the view is read. A word is
/// taken as a reference wherever an id could be, so a literal that happens
/// to equal a sampler's id counts it too. Left out as well: a sampler with
/// no binding, one whose type does not lead to a sampled image within a few
/// steps, and a binding read as two different shapes, which no texture can
/// be right for and is left to the driver. The last two are in
/// [`Samplers::read`], which asks only whether a binding is read.
pub(crate) fn samplers(words: &[u32], stage: ShaderStage, entry: &str) -> Samplers {
    use std::collections::{HashMap, HashSet};
    let mut images: HashMap<u32, SampledShape> = HashMap::new();
    // Sampled images, arrays and pointers, each to the type it wraps.
    let mut wraps: HashMap<u32, u32> = HashMap::new();
    let mut sampled_images = HashSet::new();
    let mut variables: Vec<(u32, u32)> = Vec::new();
    let mut bindings: HashMap<u32, u32> = HashMap::new();
    let mut sets: HashMap<u32, u32> = HashMap::new();
    // Decoration groups, each to the ids it decorates.
    let mut groups: Vec<(u32, Vec<u32>)> = Vec::new();
    let mut entry_function = None;
    // Every word inside each function, which holds whatever it refers to.
    let mut referred: HashMap<u32, Vec<u32>> = HashMap::new();
    let mut function: Option<u32> = None;
    let mut at = HEADER_WORDS;
    while at < words.len() {
        let count = (words[at] >> 16) as usize;
        let op = &words[at..at + count];
        let opcode = words[at] & 0xffff;
        if let Some(current) = function {
            if opcode == OP_FUNCTION_END {
                function = None;
            } else if opcode != OP_LINE {
                // A line number is no reference, and is often a small number
                // that some id is too.
                referred.entry(current).or_default().extend(&op[1..]);
            }
            at += count;
            continue;
        }
        match (opcode, count) {
            (OP_ENTRY_POINT, 4..) if op[1] == stage.execution_model() => {
                let name: Vec<u8> = op[3..]
                    .iter()
                    .flat_map(|w| w.to_le_bytes())
                    .take_while(|b| *b != 0)
                    .collect();
                if name == entry.as_bytes() {
                    entry_function = Some(op[2]);
                }
            }
            (OP_FUNCTION, 5..) => function = Some(op[2]),
            // Result, sampled type, dim, depth, arrayed, multisampled, ...
            (OP_TYPE_IMAGE, 9..) => {
                let arrayed = op[5] != 0;
                let multisampled = op[6] != 0;
                let shape = match (op[3], arrayed, multisampled) {
                    (DIM_2D, false, false) => SampledShape::Flat,
                    (DIM_2D, true, false) => SampledShape::Array,
                    (DIM_CUBE, false, false) => SampledShape::Cube,
                    _ => SampledShape::Other,
                };
                images.insert(op[1], shape);
            }
            (OP_TYPE_SAMPLED_IMAGE, 3..) => {
                wraps.insert(op[1], op[2]);
                sampled_images.insert(op[1]);
            }
            (OP_TYPE_ARRAY, 4..) | (OP_TYPE_RUNTIME_ARRAY, 3..) => {
                wraps.insert(op[1], op[2]);
            }
            (OP_TYPE_POINTER, 4..) if op[2] == STORAGE_UNIFORM_CONSTANT => {
                wraps.insert(op[1], op[3]);
            }
            (OP_VARIABLE, 4..) if op[3] == STORAGE_UNIFORM_CONSTANT => {
                variables.push((op[2], op[1]));
            }
            (OP_DECORATE, 4..) if op[2] == DECORATION_BINDING => {
                bindings.insert(op[1], op[3]);
            }
            (OP_DECORATE, 4..) if op[2] == DECORATION_DESCRIPTOR_SET => {
                sets.insert(op[1], op[3]);
            }
            (OP_GROUP_DECORATE, 2..) => groups.push((op[1], op[2..].to_vec())),
            _ => {}
        }
        at += count;
    }
    // A group's binding and set are its targets', unless a target has its
    // own. A group is never itself a target here, as SPIR-V forbids.
    for (group, targets) in &groups {
        for target in targets {
            if let Some(&binding) = bindings.get(group) {
                bindings.entry(*target).or_insert(binding);
            }
            if let Some(&set) = sets.get(group) {
                sets.entry(*target).or_insert(set);
            }
        }
    }

    // What the entry point reaches: its function, every function named in
    // a reached one, and every id any of them names.
    let mut reached = HashSet::new();
    let mut functions: Vec<u32> = entry_function.into_iter().collect();
    let mut seen_functions: HashSet<u32> = functions.iter().copied().collect();
    while let Some(current) = functions.pop() {
        for &word in referred.get(&current).map(Vec::as_slice).unwrap_or(&[]) {
            reached.insert(word);
            if referred.contains_key(&word) && seen_functions.insert(word) {
                functions.push(word);
            }
        }
    }

    let mut shapes: Vec<(u32, SampledShape)> = Vec::new();
    let mut read: Vec<u32> = Vec::new();
    let mut conflicting = HashSet::new();
    for (variable, pointer) in variables {
        if !reached.contains(&variable) || sets.get(&variable).copied().unwrap_or(0) != 0 {
            continue;
        }
        let Some(&binding) = bindings.get(&variable) else {
            continue;
        };
        if !read.contains(&binding) {
            read.push(binding);
        }
        // Pointer, then any arrays, then the sampled image, then the image:
        // a few steps, bounded so that a module whose types name each other
        // in a loop is not walked forever.
        let mut ty = pointer;
        let mut sampled = false;
        for _ in 0..8 {
            if let Some(&shape) = images.get(&ty) {
                if sampled {
                    match shapes.iter().find(|(b, _)| *b == binding) {
                        Some((_, other)) if *other != shape => {
                            conflicting.insert(binding);
                        }
                        Some(_) => {}
                        None => shapes.push((binding, shape)),
                    }
                }
                break;
            }
            // Only a combined image and sampler is a texture binding here;
            // an image alone is something else.
            sampled |= sampled_images.contains(&ty);
            let Some(&inner) = wraps.get(&ty) else {
                break;
            };
            ty = inner;
        }
    }
    shapes.retain(|(binding, _)| !conflicting.contains(binding));
    Samplers { shapes, read }
}

impl VulkanContext {
    /// Make a shader from a SPIR-V module, for the entry point `entry`.
    ///
    /// Refused when the words are not a module that holds that entry point
    /// for that stage, before the driver sees them.
    pub fn gpu_create_shader(
        &mut self,
        stage: ShaderStage,
        words: &[u32],
        entry: &str,
    ) -> Result<Shader> {
        self.alive()?;
        check_spirv(words, stage, entry)?;
        let samplers = samplers(words, stage, entry);
        let entry = CString::new(entry)
            .map_err(|_| Error::Unsupported("an entry point name with a NUL in it"))?;
        let info = vk::ShaderModuleCreateInfo::default().code(words);
        // SAFETY: `words` is a walkable SPIR-V module, checked above.
        let module = unsafe { self.raw_device().create_shader_module(&info, None) }
            .map_err(|e| backend_err("create_shader_module", e))?;
        Ok(Shader {
            generation: self.generation.clone(),
            module: Arc::new(Module {
                module,
                device: Arc::downgrade(&self.owner),
            }),
            stage,
            entry,
            samplers,
        })
    }

    /// Release a shader.
    ///
    /// At any time: a program made from it keeps the module for the pipelines
    /// it has yet to build.
    pub fn gpu_destroy_shader(&mut self, shader: Shader) {
        // Released by the device that made it, which after a recovery is a
        // retired one; see `crate::generation`.
        match self.maker(&shader) {
            crate::device::Maker::This => self.release_retired(),
            crate::device::Maker::Retired(index) => {
                self.retired_mut(index).gpu_destroy_shader(shader);
                self.prune_retired();
                return;
            }
            // Another context's. Dropping it is enough: the module knows its
            // own device, and goes with the last thing holding it.
            crate::device::Maker::Other => return,
        }
        // The module goes now, or with the last program made from it.
        drop(shader);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sampled_shapes(words: &[u32], stage: ShaderStage, entry: &str) -> Vec<(u32, SampledShape)> {
        samplers(words, stage, entry).shapes
    }

    /// A module of one `OpEntryPoint` for `model` named `name`.
    fn module(model: u32, name: &str) -> Vec<u32> {
        let mut bytes = name.as_bytes().to_vec();
        bytes.push(0);
        while bytes.len() % 4 != 0 {
            bytes.push(0);
        }
        let name_words: Vec<u32> = bytes
            .chunks(4)
            .map(|c| u32::from_le_bytes([c[0], c[1], c[2], c[3]]))
            .collect();
        let count = 3 + name_words.len() as u32;
        let mut words = vec![SPIRV_MAGIC, 0x0001_0000, 0, 8, 0];
        words.push((count << 16) | OP_ENTRY_POINT);
        words.push(model);
        words.push(1);
        words.extend(name_words);
        words
    }

    /// The entry point is found by its stage and its whole name, and a
    /// module without it, or that is not one, is refused.
    #[test]
    fn a_module_is_checked_for_its_entry_point() {
        let vertex = module(0, "main");
        assert!(check_spirv(&vertex, ShaderStage::Vertex, "main").is_ok());
        assert!(check_spirv(&vertex, ShaderStage::Fragment, "main").is_err());
        assert!(check_spirv(&vertex, ShaderStage::Vertex, "mai").is_err());
        assert!(check_spirv(&vertex, ShaderStage::Vertex, "main2").is_err());
        let long = module(4, "a_longer_entry_point_name");
        assert!(check_spirv(&long, ShaderStage::Fragment, "a_longer_entry_point_name").is_ok());

        assert!(check_spirv(&[], ShaderStage::Vertex, "main").is_err());
        assert!(check_spirv(&[0; 16], ShaderStage::Vertex, "main").is_err());
        assert!(check_spirv(&vertex[..5], ShaderStage::Vertex, "main").is_err());
    }

    /// A binding is read where the entry point's code names it, and not where
    /// the module only declares it or a line number happens to be its id.
    #[test]
    fn a_binding_is_read_where_the_code_names_it() {
        let read = |words: &[u32]| samplers(words, ShaderStage::Vertex, "main").read;
        let placed = words_of(include_bytes!("../../tests/gpu_shaders/placed.vert.spv"));
        assert_eq!(read(&placed), [0]);
        let mut declared = words_of(include_bytes!("../../tests/gpu_shaders/declared.vert.spv"));
        assert!(read(&declared).is_empty());

        // An `OpLine` of every small number, before the function's end.
        let mut at = HEADER_WORDS;
        while declared[at] & 0xffff != OP_FUNCTION_END {
            at += (declared[at] >> 16) as usize;
        }
        let bound = declared[3];
        let lines = (1..bound).flat_map(|line| [(4 << 16) | OP_LINE, 1, line, 1]);
        declared.splice(at..at, lines);
        assert!(read(&declared).is_empty());
    }

    /// An instruction whose length is zero, or runs past the module's end,
    /// ends the walk with a refusal: neither a hang nor a read outside.
    #[test]
    fn a_malformed_module_is_refused_not_walked_off() {
        let mut zero = module(0, "main");
        zero.push(OP_ENTRY_POINT);
        assert!(check_spirv(&zero, ShaderStage::Vertex, "main").is_err());

        let mut past = module(0, "main");
        past.push((40 << 16) | 1);
        assert!(check_spirv(&past, ShaderStage::Vertex, "main").is_err());

        let truncated = module(0, "main");
        assert!(check_spirv(
            &truncated[..truncated.len() - 1],
            ShaderStage::Vertex,
            "main"
        )
        .is_err());
    }

    /// Each combined sampler of set 0 is read as the shape it declares,
    /// an array of them as its element; a sampler of another set, and an
    /// image or a sampler alone, are not texture bindings here and are left
    /// out.
    #[test]
    fn each_combined_sampler_of_set_0_is_read_as_its_shape() {
        let words = words_of(include_bytes!("../../tests/gpu_shaders/shapes.frag.spv"));
        assert!(check_spirv(&words, ShaderStage::Fragment, "main").is_ok());
        let mut shapes = sampled_shapes(&words, ShaderStage::Fragment, "main");
        shapes.sort_by_key(|(binding, _)| *binding);
        assert_eq!(
            shapes,
            [
                (1, SampledShape::Flat),
                (2, SampledShape::Array),
                (3, SampledShape::Cube),
                (4, SampledShape::Flat),
                (5, SampledShape::Other),
                (9, SampledShape::Other),
                (10, SampledShape::Other),
            ]
        );
    }

    /// A module whose types name each other in a loop is walked a bounded
    /// number of steps, and its sampler left out, rather than walked forever.
    #[test]
    fn a_type_loop_is_not_walked_forever() {
        let mut words = module(4, "main");
        // %2 = OpTypePointer UniformConstant %3; %3 = OpTypeArray %2 ...;
        // %4 = OpVariable %2 UniformConstant, at binding 1 of set 0.
        words.extend([(4 << 16) | OP_TYPE_POINTER, 2, STORAGE_UNIFORM_CONSTANT, 3]);
        words.extend([(4 << 16) | OP_TYPE_ARRAY, 3, 2, 9]);
        words.extend([(4 << 16) | OP_VARIABLE, 2, 4, STORAGE_UNIFORM_CONSTANT]);
        words.extend([(4 << 16) | OP_DECORATE, 4, DECORATION_BINDING, 1]);
        // The function the entry point names, and a load of the variable in
        // it, so that the sampler is reached and its type walked.
        // %1 = OpFunction %6 None %7, the id the entry point names.
        words.extend([(5 << 16) | OP_FUNCTION, 6, 1, 0, 7]);
        words.extend([(4 << 16) | 61, 2, 5, 4]);
        words.push((1 << 16) | OP_FUNCTION_END);
        assert!(check_spirv(&words, ShaderStage::Fragment, "main").is_ok());
        assert!(sampled_shapes(&words, ShaderStage::Fragment, "main").is_empty());
    }

    fn words_of(bytes: &[u8]) -> Vec<u32> {
        bytes
            .chunks_exact(4)
            .map(|c| u32::from_le_bytes([c[0], c[1], c[2], c[3]]))
            .collect()
    }

    /// Only what the entry point reads counts: in a module of two entry
    /// points that read one binding as different shapes, each sees its own;
    /// a sampler declared and never read is left out; a shadow sampler is
    /// the shape of its view.
    #[test]
    fn only_the_samplers_an_entry_point_reads_count() {
        let multi = words_of(include_bytes!("../../tests/gpu_shaders/multi_entry.spv"));
        assert_eq!(
            sampled_shapes(&multi, ShaderStage::Fragment, "flat"),
            [(1, SampledShape::Flat)]
        );
        assert_eq!(
            sampled_shapes(&multi, ShaderStage::Fragment, "arr"),
            [(1, SampledShape::Array)]
        );
        assert!(sampled_shapes(&multi, ShaderStage::Vertex, "flat").is_empty());

        let unused = words_of(include_bytes!("../../tests/gpu_shaders/unused.frag.spv"));
        assert_eq!(
            sampled_shapes(&unused, ShaderStage::Fragment, "main"),
            [(2, SampledShape::Flat)]
        );
    }

    /// A set given by a decoration group counts: a sampler put in set 1
    /// that way is not one of set 0's.
    #[test]
    fn a_set_from_a_decoration_group_counts() {
        let grouped = words_of(include_bytes!("../../tests/gpu_shaders/group_set.spv"));
        assert!(check_spirv(&grouped, ShaderStage::Fragment, "main").is_ok());
        assert!(sampled_shapes(&grouped, ShaderStage::Fragment, "main").is_empty());
    }
}
