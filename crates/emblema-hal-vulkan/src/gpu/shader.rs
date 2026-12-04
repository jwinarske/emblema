//! Shader modules from an application's SPIR-V.

use std::ffi::CString;

use ash::vk;
use emblema_hal::{Error, Result};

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

/// One stage's module and the entry point in it.
///
/// Released with [`VulkanContext::gpu_destroy_shader`], once no program
/// made from it is still in use.
#[derive(Debug)]
pub struct Shader {
    pub(crate) module: vk::ShaderModule,
    pub(crate) stage: ShaderStage,
    pub(crate) entry: CString,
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
const OP_ENTRY_POINT: u32 = 15;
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
        let entry = CString::new(entry)
            .map_err(|_| Error::Unsupported("an entry point name with a NUL in it"))?;
        let info = vk::ShaderModuleCreateInfo::default().code(words);
        // SAFETY: `words` is a walkable SPIR-V module, checked above.
        let module = unsafe { self.raw_device().create_shader_module(&info, None) }
            .map_err(|e| backend_err("create_shader_module", e))?;
        Ok(Shader {
            generation: self.generation.clone(),
            module,
            stage,
            entry,
        })
    }

    /// Release a shader.
    ///
    /// A pipeline already built from it does not need it again; a program
    /// that may still build one does, so its programs go first.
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
            // Another context's, which this one did not allocate and must not
            // free; dropped as it is.
            crate::device::Maker::Other => return,
        }
        // SAFETY: the caller has given it up, and pipelines keep nothing of
        // a module once they are built.
        unsafe { self.raw_device().destroy_shader_module(shader.module, None) };
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
}
