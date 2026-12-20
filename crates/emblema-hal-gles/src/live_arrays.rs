//! Keeping every element of a uniform-block array in a caller's program.
//!
//! On a Vivante GC7000UL, a draw whose fragment shader reads some but not all
//! elements of an array in a uniform block -- `stops[0]` and `stops[1]` of
//! four, at constant indices -- reads and writes past the end of a heap block
//! the driver allocated for the context. Small processes survive it; larger
//! ones segfault in `gcoSHADER_BindUniform` or abort later with the heap
//! corrupt. The reproducer and the measurements are VIV-8 in
//! <https://github.com/jwinarske/vivante-spirv-crash>.
//!
//! Which elements count as read is the driver compiler's decision, not the
//! source's: a program that reads the other elements only to multiply them by
//! zero, or that copies the whole array to a local first, still triggers it.
//! And the driver does not say what it kept -- the active-uniform queries
//! report the declared array either way. So no reading of the source can tell
//! a safe program from an unsafe one, and refusing either way would refuse the
//! wrong ones.
//!
//! What does work is keeping every element live. The caller's `main` is
//! renamed, and a new one calls it and then, on a branch no fragment takes,
//! reads every element of each block array through an index the compiler
//! cannot fold and adds the result into the program's output. The branch
//! tests `gl_FragCoord.x < -1.0`, which window coordinates never satisfy, so
//! the picture is the caller's to the bit. Measured on the board: no read or
//! write outside a heap block for any of the shapes that triggered it, and the
//! same pixels.
//!
//! The rewrite is applied under `Workaround::KeepUniformArrays`, which is on for
//! a Vivante driver; elsewhere the caller's
//! source is compiled as given.

/// The name the caller's `main` is given, so the added one can call it.
const CALLER_MAIN: &str = "emblema_caller_main";

/// What every name this adds begins with. A source that already uses such a
/// name is refused rather than risk one hiding the other.
const RESERVED_PREFIX: &str = "emblema_";

/// How much source the rewrite may add. Every read names its whole path, so
/// deeply nested arrays of structs grow it quickly; past this the program is
/// refused rather than handed to a driver on a board with little memory.
const MOST_ADDED_BYTES: usize = 256 * 1024;

/// The caller's `source` with every uniform-block array kept live, or `None`
/// when it declares no uniform-block array and there is nothing to keep.
///
/// The error is a sentence for a caller: what in their source this could not
/// work with.
pub(crate) fn keep_block_arrays_live(source: &str) -> Result<Option<String>, String> {
    let code = blank_comments(source)
        .ok_or_else(|| "its comments could not be told apart from its code".to_owned())?;
    let tokens = tokenize(&code)?;
    if let Some(taken) = tokens
        .iter()
        .find(|t| t.kind == Kind::Ident && t.text.starts_with(RESERVED_PREFIX))
    {
        return Err(format!(
            "the source uses the name `{}`, and names beginning `{RESERVED_PREFIX}` \
             are the ones this backend adds on this driver",
            taken.text
        ));
    }
    let declarations = parse(&tokens)?;
    let mut reads = Vec::new();
    for block in &declarations.blocks {
        for path in block.paths() {
            for member in &block.members {
                member_reads(
                    &join(&path, &member.name),
                    member,
                    &declarations.structs,
                    &mut reads,
                    0,
                )?;
            }
        }
    }
    if reads.is_empty() {
        return Ok(None);
    }
    let Some(output) = declarations.output else {
        return Err(
            "the program declares no fragment output to keep its uniform \
                    arrays live through"
                .to_owned(),
        );
    };
    if !declarations.has_main {
        return Err("the program has no `main`".to_owned());
    }

    // Every `main` renamed, the definition and anything else so named, which
    // keeps the program meaning what it did. Preprocessor lines are not
    // tokens, and a `#define` that names `main` is refused in `tokenize`.
    let mut renamed = String::with_capacity(source.len() + 512);
    let mut at = 0;
    for token in tokens
        .iter()
        .filter(|t| t.kind == Kind::Ident && t.text == "main")
    {
        renamed.push_str(&source[at..token.start]);
        renamed.push_str(CALLER_MAIN);
        at = token.start + token.text.len();
    }
    renamed.push_str(&source[at..]);
    if !renamed.ends_with('\n') {
        renamed.push('\n');
    }

    renamed.push_str(
        "\n// Added by keep-uniform-arrays: each uniform-block array read whole, on a\n\
         // branch no fragment takes, so the compiler keeps every element. See\n\
         // VIV-8 in github.com/jwinarske/vivante-spirv-crash.\n\
         void main() {\n",
    );
    renamed.push_str(&format!("    {CALLER_MAIN}();\n"));
    renamed.push_str("    if (gl_FragCoord.x < -1.0) {\n");
    renamed.push_str("        int emblema_at = int(gl_FragCoord.y);\n");
    renamed.push_str("        highp float emblema_keep = 0.0;\n");
    for read in &reads {
        renamed.push_str(&format!("        emblema_keep += {read};\n"));
    }
    renamed.push_str(&format!(
        "        {} += {}(emblema_keep);\n",
        output.target, output.ty
    ));
    renamed.push_str("    }\n}\n");
    if renamed.len() - source.len() > MOST_ADDED_BYTES {
        return Err(format!(
            "keeping its uniform arrays live would add more than {} KiB of source",
            MOST_ADDED_BYTES / 1024
        ));
    }
    Ok(Some(renamed))
}

/// `path.name`, or `name` alone for a block with no instance name.
fn join(path: &str, name: &str) -> String {
    if path.is_empty() {
        name.to_owned()
    } else {
        format!("{path}.{name}")
    }
}

/// How deep struct members may nest before the source is taken to be
/// circular. GLSL forbids a recursive struct; this keeps a malformed one from
/// recursing without end.
const MOST_NESTING: usize = 16;

/// How many reads the added `main` may hold. Structs of structs multiply, so a
/// legal source can ask for far more than a driver compiles in reasonable
/// time; past this the program is refused rather than handed over.
const MOST_READS: usize = 4096;

/// A declared name as the rewritten source spells it: `main` is renamed
/// everywhere, so a member or instance of that name is too.
fn spelled(name: &str) -> String {
    if name == "main" {
        CALLER_MAIN.to_owned()
    } else {
        name.to_owned()
    }
}

/// The reads that keep `member`, reached through `path`, whole: every element
/// if it is an array, and every array inside it if it is a struct.
fn member_reads(
    path: &str,
    member: &Member,
    structs: &[Struct],
    reads: &mut Vec<String>,
    depth: usize,
) -> Result<(), String> {
    if depth > MOST_NESTING {
        return Err("the uniform block's structs nest too deeply".to_owned());
    }
    if let Some(size) = &member.size {
        let element = indexed(path, size);
        return whole_reads(&element, &member.ty, structs, reads, depth + 1);
    }
    if let Some(inner) = structs.iter().find(|s| s.name == member.ty) {
        for field in &inner.members {
            member_reads(&join(path, &field.name), field, structs, reads, depth + 1)?;
        }
    }
    Ok(())
}

/// An element of the array at `path`, of declared size `size`, at an index the
/// compiler cannot fold. The size rather than `.length()`, which would repeat
/// the path and double it at every nested array.
fn indexed(path: &str, size: &str) -> String {
    format!("{path}[clamp(emblema_at, 0, ({size}) - 1)]")
}

/// The reads that use every component of `expr`, a value of type `ty`.
fn whole_reads(
    expr: &str,
    ty: &str,
    structs: &[Struct],
    reads: &mut Vec<String>,
    depth: usize,
) -> Result<(), String> {
    if depth > MOST_NESTING {
        return Err("the uniform block's structs nest too deeply".to_owned());
    }
    if let Some(inner) = structs.iter().find(|s| s.name == ty) {
        for field in &inner.members {
            let path = format!("{expr}.{}", field.name);
            if let Some(size) = &field.size {
                let element = indexed(&path, size);
                whole_reads(&element, &field.ty, structs, reads, depth + 1)?;
            } else {
                whole_reads(&path, &field.ty, structs, reads, depth + 1)?;
            }
        }
        return Ok(());
    }
    if reads.len() >= MOST_READS {
        return Err(format!(
            "its uniform blocks hold more than {MOST_READS} values to keep live"
        ));
    }
    reads.push(scalar_of(expr, ty).ok_or_else(|| {
        format!("a uniform-block array holds `{ty}`, which this backend cannot keep live")
    })?);
    Ok(())
}

/// A float that depends on every component of `expr`, of basic type `ty`.
fn scalar_of(expr: &str, ty: &str) -> Option<String> {
    let vector = |n: char, value: &str| format!("dot({value}, vec{n}(1.0))");
    match ty {
        "float" => Some(expr.to_owned()),
        "int" | "uint" | "bool" => Some(format!("float({expr})")),
        "vec2" | "vec3" | "vec4" => Some(vector(ty.chars().last()?, expr)),
        "ivec2" | "ivec3" | "ivec4" | "uvec2" | "uvec3" | "uvec4" | "bvec2" | "bvec3" | "bvec4" => {
            let n = ty.chars().last()?;
            Some(vector(n, &format!("vec{n}({expr})")))
        }
        _ => {
            // matC or matCxR: C columns of R rows.
            let shape = ty.strip_prefix("mat")?;
            let (columns, rows) = match shape.split_once('x') {
                Some((c, r)) => (c, r),
                None => (shape, shape),
            };
            let columns: usize = columns.parse().ok()?;
            let rows: char = rows.chars().next()?;
            if !(2..=4).contains(&columns) || !('2'..='4').contains(&rows) {
                return None;
            }
            let sum: Vec<String> = (0..columns)
                .map(|c| vector(rows, &format!("{expr}[{c}]")))
                .collect();
            Some(format!("({})", sum.join(" + ")))
        }
    }
}

/// `source` with every comment replaced by spaces, newlines kept, so a byte
/// offset means the same thing in both.
fn blank_comments(source: &str) -> Option<String> {
    let bytes = source.as_bytes();
    let mut out = bytes.to_vec();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'/' && bytes.get(i + 1) == Some(&b'/') {
            while i < bytes.len() && bytes[i] != b'\n' && bytes[i] != b'\r' {
                out[i] = b' ';
                i += 1;
            }
        } else if bytes[i] == b'/' && bytes.get(i + 1) == Some(&b'*') {
            let mut j = i;
            while j < bytes.len() && !(bytes[j] == b'*' && bytes.get(j + 1) == Some(&b'/')) {
                if bytes[j] != b'\n' && bytes[j] != b'\r' {
                    out[j] = b' ';
                }
                j += 1;
            }
            // The closing `*/`, if there is one.
            for byte in out.iter_mut().take(j + 2).skip(j) {
                *byte = b' ';
            }
            i = j + 2;
        } else {
            i += 1;
        }
    }
    // Only ASCII bytes were replaced, and only with ASCII, so a multi-byte
    // character is either untouched or wholly blanked byte by byte inside a
    // comment. Should that ever not hold, the caller refuses the program
    // rather than read a source it cannot see.
    String::from_utf8(out).ok()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kind {
    Ident,
    Number,
    Punct,
}

#[derive(Debug)]
struct Token<'a> {
    kind: Kind,
    text: &'a str,
    start: usize,
    /// Inside an `#if`, `#ifdef` or `#ifndef`, which this does not evaluate.
    conditional: bool,
}

/// Identifiers, numbers and single punctuation characters, with preprocessor
/// lines left out.
///
/// The preprocessor is not run, so a source it could change the meaning of
/// is refused: a `#define` that declares or names what this rewrites, and a
/// line continuation outside a directive. Code inside a conditional is
/// tokenized and marked, and `parse` refuses a block or struct found there.
fn tokenize(code: &str) -> Result<Vec<Token<'_>>, String> {
    let bytes = code.as_bytes();
    let mut tokens = Vec::new();
    let mut i = 0;
    let mut line_start = true;
    let mut conditional = 0usize;
    while i < bytes.len() {
        let c = bytes[i];
        if c == b'\n' || c == b'\r' {
            line_start = true;
            i += 1;
            continue;
        }
        if c.is_ascii_whitespace() {
            i += 1;
            continue;
        }
        if c == b'#' && line_start {
            let start = i + 1;
            // To the end of the line, joined across `\` continuations.
            while i < bytes.len() {
                if bytes[i] == b'\\' {
                    i += 1;
                    if bytes.get(i) == Some(&b'\r') {
                        i += 1;
                    }
                    if bytes.get(i) == Some(&b'\n') {
                        i += 1;
                    }
                    continue;
                }
                if bytes[i] == b'\n' || bytes[i] == b'\r' {
                    break;
                }
                i += 1;
            }
            directive(&code[start..i], &mut conditional)?;
            continue;
        }
        if c == b'\\' {
            return Err(
                "it continues a line with `\\` outside a preprocessor directive, \
                        which this backend does not follow"
                    .to_owned(),
            );
        }
        line_start = false;
        let start = i;
        let kind = if c.is_ascii_alphabetic() || c == b'_' {
            while i < bytes.len() && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'_') {
                i += 1;
            }
            Kind::Ident
        } else if c.is_ascii_digit()
            || (c == b'.' && bytes.get(i + 1).is_some_and(u8::is_ascii_digit))
        {
            while i < bytes.len() && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'.') {
                i += 1;
            }
            Kind::Number
        } else {
            // One character, whole: a non-ASCII byte is skipped with the rest
            // of its character, which no declaration this reads contains.
            let width = code[i..].chars().next().map_or(1, char::len_utf8);
            i += width;
            Kind::Punct
        };
        tokens.push(Token {
            kind,
            text: &code[start..i],
            start,
            conditional: conditional > 0,
        });
    }
    Ok(tokens)
}

/// One preprocessor directive, `#` removed: conditionals counted, and a
/// `#define` refused if it could hide a declaration this has to see.
fn directive(text: &str, conditional: &mut usize) -> Result<(), String> {
    let mut words = text
        .split(|c: char| !(c.is_ascii_alphanumeric() || c == '_'))
        .filter(|w| !w.is_empty());
    match words.next() {
        Some("if" | "ifdef" | "ifndef") => *conditional += 1,
        Some("endif") => *conditional = conditional.saturating_sub(1),
        Some("define") => {
            let hides = text.contains('{')
                || words.any(|w| {
                    matches!(w, "uniform" | "struct" | "main" | "out")
                        || w.starts_with(RESERVED_PREFIX)
                });
            if hides {
                return Err("a `#define` declares or names part of the program's \
                            interface, which this backend cannot see through"
                    .to_owned());
            }
        }
        _ => {}
    }
    Ok(())
}

#[derive(Debug)]
struct Member {
    ty: String,
    name: String,
    /// The declared size's source text, for an array.
    size: Option<String>,
}

#[derive(Debug)]
struct Struct {
    name: String,
    members: Vec<Member>,
}

#[derive(Debug)]
struct Block {
    /// The instance name, if the block has one.
    instance: Option<String>,
    /// How many instances, for a block array; `None` for a single block.
    instances: Option<usize>,
    members: Vec<Member>,
}

impl Block {
    /// What each instance's members are reached through: the instance name,
    /// each element of a block array, or nothing for a block with no name.
    fn paths(&self) -> Vec<String> {
        match (&self.instance, self.instances) {
            (None, _) => vec![String::new()],
            (Some(name), None) => vec![name.clone()],
            (Some(name), Some(count)) => (0..count).map(|k| format!("{name}[{k}]")).collect(),
        }
    }
}

#[derive(Debug)]
struct Output {
    /// What to add into: the output, or its first element for an array.
    target: String,
    ty: String,
}

#[derive(Debug, Default)]
struct Declarations {
    structs: Vec<Struct>,
    blocks: Vec<Block>,
    output: Option<Output>,
    has_main: bool,
}

/// Qualifiers a member or output declaration may carry before its type.
const QUALIFIERS: &[&str] = &[
    "highp",
    "mediump",
    "lowp",
    "row_major",
    "column_major",
    "invariant",
    "flat",
    "smooth",
    "centroid",
    "precise",
    "const",
];

/// The top-level declarations this needs: structs, uniform blocks, the first
/// fragment output, and whether `main` is there.
fn parse(tokens: &[Token<'_>]) -> Result<Declarations, String> {
    let mut found = Declarations::default();
    let mut i = 0;
    let mut statement_start = 0;
    while i < tokens.len() {
        let t = &tokens[i];
        match t.text {
            ";" => {
                i += 1;
                statement_start = i;
            }
            "{" => {
                // A struct, a block, or a function body.
                let before = &tokens[statement_start..i];
                let close = matching(tokens, i)?;
                let declares = before
                    .iter()
                    .any(|t| t.text == "struct" || t.text == "uniform");
                if declares && t.conditional {
                    return Err("it declares a struct or uniform block inside `#if`, \
                                which this backend does not evaluate"
                        .to_owned());
                }
                if before.len() >= 2
                    && before[before.len() - 2].text == "struct"
                    && before[before.len() - 1].kind == Kind::Ident
                {
                    found.structs.push(Struct {
                        name: before[before.len() - 1].text.to_owned(),
                        members: members(&tokens[i + 1..close])?,
                    });
                    i = close + 1;
                    // Declarators after a struct body, if any, run to `;`.
                    continue;
                }
                let uniform = before.iter().position(|t| t.text == "uniform");
                if let Some(u) = uniform {
                    if before.len() == u + 2 && before[u + 1].kind == Kind::Ident {
                        let (instance, instances, end) = block_instance(tokens, close + 1)?;
                        found.blocks.push(Block {
                            instance,
                            instances,
                            members: members(&tokens[i + 1..close])?,
                        });
                        i = end;
                        statement_start = i;
                        continue;
                    }
                }
                if before.len() >= 3
                    && before[0].text == "void"
                    && before[1].text == "main"
                    && before[2].text == "("
                {
                    found.has_main = true;
                }
                i = close + 1;
                statement_start = i;
            }
            "out" if found.output.is_none() && i == first_after_layout(tokens, statement_start) => {
                found.output = output(tokens, i + 1);
                i += 1;
            }
            _ => i += 1,
        }
    }
    Ok(found)
}

/// The first token of a statement after any `layout(...)`, where a storage
/// qualifier such as `out` sits.
fn first_after_layout(tokens: &[Token<'_>], start: usize) -> usize {
    let mut i = start;
    while i < tokens.len() && tokens[i].text == "layout" {
        match tokens.get(i + 1) {
            Some(t) if t.text == "(" => match matching_paren(tokens, i + 1) {
                Some(close) => i = close + 1,
                None => return i,
            },
            _ => return i,
        }
    }
    i
}

/// The output declared after `out` at `i`: a precision, a type and a name,
/// with an array's first element as the target.
fn output(tokens: &[Token<'_>], mut i: usize) -> Option<Output> {
    while tokens.get(i).is_some_and(|t| QUALIFIERS.contains(&t.text)) {
        i += 1;
    }
    let ty = tokens.get(i)?;
    let name = tokens.get(i + 1)?;
    if ty.kind != Kind::Ident || name.kind != Kind::Ident {
        return None;
    }
    let array = tokens.get(i + 2).is_some_and(|t| t.text == "[");
    Some(Output {
        target: if array {
            format!("{}[0]", name.text)
        } else {
            name.text.to_owned()
        },
        ty: ty.text.to_owned(),
    })
}

/// What follows a block's closing brace at `i`: an optional instance name and
/// array size, up to the `;`. Returns them and the index after the `;`.
fn block_instance(
    tokens: &[Token<'_>],
    i: usize,
) -> Result<(Option<String>, Option<usize>, usize), String> {
    match tokens.get(i) {
        Some(t) if t.text == ";" => Ok((None, None, i + 1)),
        Some(t) if t.kind == Kind::Ident => {
            let name = spelled(t.text);
            match tokens.get(i + 1) {
                Some(t) if t.text == ";" => Ok((Some(name), None, i + 2)),
                Some(t) if t.text == "[" => {
                    let size = tokens
                        .get(i + 2)
                        .filter(|t| t.kind == Kind::Number)
                        .and_then(|t| t.text.trim_end_matches(['u', 'U']).parse().ok())
                        .ok_or_else(|| {
                            format!(
                                "the uniform block array `{name}` needs a literal size for \
                                 this backend to keep its arrays live"
                            )
                        })?;
                    match (tokens.get(i + 3), tokens.get(i + 4)) {
                        (Some(a), Some(b)) if a.text == "]" && b.text == ";" => {
                            Ok((Some(name), Some(size), i + 5))
                        }
                        _ => Err(format!("cannot read the declaration of `{name}`")),
                    }
                }
                _ => Err(format!("cannot read the declaration of `{name}`")),
            }
        }
        _ => Err("cannot read a uniform block's declaration".to_owned()),
    }
}

/// The members declared between a struct's or a block's braces.
fn members(tokens: &[Token<'_>]) -> Result<Vec<Member>, String> {
    let mut out = Vec::new();
    for declaration in tokens.split(|t| t.text == ";") {
        let mut i = first_after_layout(declaration, 0);
        while declaration
            .get(i)
            .is_some_and(|t| QUALIFIERS.contains(&t.text))
        {
            i += 1;
        }
        let Some(ty) = declaration.get(i) else {
            continue;
        };
        if ty.kind != Kind::Ident {
            return Err(format!(
                "cannot read the member declaration at `{}`",
                ty.text
            ));
        }
        i += 1;
        // `float[4] name`: the array on the type.
        let mut type_size = None;
        if declaration.get(i).is_some_and(|t| t.text == "[") {
            let (end, size) = array_size(declaration, i)?;
            i = end;
            type_size = Some(size);
        }
        // One or more declarators, each a name and perhaps its own size.
        loop {
            let Some(name) = declaration.get(i).filter(|t| t.kind == Kind::Ident) else {
                return Err(format!("cannot read a member of type `{}`", ty.text));
            };
            i += 1;
            let mut size = type_size.clone();
            if declaration.get(i).is_some_and(|t| t.text == "[") {
                let (end, declared) = array_size(declaration, i)?;
                i = end;
                size = Some(declared);
            }
            out.push(Member {
                ty: ty.text.to_owned(),
                name: spelled(name.text),
                size,
            });
            match declaration.get(i) {
                Some(t) if t.text == "," => i += 1,
                None => break,
                Some(t) => return Err(format!("cannot read a member declaration at `{}`", t.text)),
            }
        }
    }
    Ok(out)
}

/// The index after the `]` that closes the `[` at `i`, and the size between
/// them as source text.
fn array_size(tokens: &[Token<'_>], i: usize) -> Result<(usize, String), String> {
    let mut depth = 0usize;
    for (k, t) in tokens.iter().enumerate().skip(i) {
        match t.text {
            "[" => depth += 1,
            "]" => {
                depth -= 1;
                if depth == 0 {
                    let size: Vec<&str> = tokens[i + 1..k].iter().map(|t| t.text).collect();
                    if size.is_empty() {
                        return Err("an array in a uniform block has no size".to_owned());
                    }
                    return Ok((k + 1, size.join(" ")));
                }
            }
            _ => {}
        }
    }
    Err("an array size is not closed".to_owned())
}

/// The index of the `}` that closes the `{` at `open`.
fn matching(tokens: &[Token<'_>], open: usize) -> Result<usize, String> {
    let mut depth = 0usize;
    for (k, t) in tokens.iter().enumerate().skip(open) {
        match t.text {
            "{" => depth += 1,
            "}" => {
                depth -= 1;
                if depth == 0 {
                    return Ok(k);
                }
            }
            _ => {}
        }
    }
    Err("a brace is not closed".to_owned())
}

/// The index of the `)` that closes the `(` at `open`.
fn matching_paren(tokens: &[Token<'_>], open: usize) -> Option<usize> {
    let mut depth = 0usize;
    for (k, t) in tokens.iter().enumerate().skip(open) {
        match t.text {
            "(" => depth += 1,
            ")" => {
                depth -= 1;
                if depth == 0 {
                    return Some(k);
                }
            }
            _ => {}
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    fn kept(source: &str) -> String {
        keep_block_arrays_live(source)
            .expect("rewrites")
            .expect("has a block array")
    }

    #[test]
    fn a_program_without_block_arrays_is_left_alone() {
        let source = "#version 300 es\nprecision highp float;\n\
            layout(std140) uniform B { vec4 a; float b; } u;\n\
            layout(location = 0) out vec4 o;\nvoid main() { o = u.a; }\n";
        assert_eq!(keep_block_arrays_live(source), Ok(None));
    }

    #[test]
    fn every_array_of_a_struct_in_a_block_is_read_through_a_computed_index() {
        let out = kept(emblema_shaders::EFFECT_FS_GLSL);
        assert!(out.contains("void emblema_caller_main() {"), "{out}");
        assert_eq!(out.matches("void main()").count(), 1, "{out}");
        for (array, size) in [("stops", 4), ("to_local", 3), ("recolor", 4)] {
            let path = format!("_group_1_binding_0_fs.{array}");
            assert!(
                out.contains(&format!(
                    "dot({path}[clamp(emblema_at, 0, ({size}) - 1)], vec4(1.0))"
                )),
                "{array} is not kept: {out}"
            );
        }
        assert!(
            out.contains("_fs2p_location0 += vec4(emblema_keep);"),
            "{out}"
        );
        assert!(out.contains("if (gl_FragCoord.x < -1.0)"), "{out}");
    }

    #[test]
    fn a_block_without_an_instance_name_is_read_by_member_name() {
        let out = kept(
            "#version 300 es\nprecision highp float;\n\
             layout(std140) uniform B { vec4 stops[4]; mat3 m[2]; };\n\
             out highp vec4 color;\nvoid main(void) { color = stops[1]; }\n",
        );
        assert!(out.contains("dot(stops[clamp(emblema_at, 0, (4) - 1)], vec4(1.0))"));
        assert!(out.contains("m[clamp(emblema_at, 0, (2) - 1)][2]"), "{out}");
        assert!(out.contains("void emblema_caller_main(void)"), "{out}");
        assert!(out.contains("color += vec4(emblema_keep);"));
    }

    #[test]
    fn an_array_of_structs_is_read_member_by_member() {
        let out = kept(
            "#version 300 es\nprecision highp float;\n\
             struct S { float f; ivec2 i; vec4 inner[2]; };\n\
             layout(std140) uniform B { S items[3]; } u;\n\
             layout(location = 0) out vec4 o;\nvoid main() { o = vec4(u.items[0].f); }\n",
        );
        let element = "u.items[clamp(emblema_at, 0, (3) - 1)]";
        assert!(
            out.contains(&format!("emblema_keep += {element}.f;")),
            "{out}"
        );
        assert!(
            out.contains(&format!("dot(vec2({element}.i), vec2(1.0))")),
            "{out}"
        );
        assert!(
            out.contains(&format!("{element}.inner[clamp(emblema_at, 0, (2) - 1)]")),
            "{out}"
        );
    }

    #[test]
    fn a_member_named_main_is_read_by_its_new_name() {
        let out = kept(
            "#version 300 es\nprecision highp float;\n\
             uniform B { vec4 main[2]; } u;\n\
             out vec4 o;\nvoid main() { o = u.main[0]; }\n",
        );
        assert!(out.contains("o = u.emblema_caller_main[0];"), "{out}");
        assert!(out.contains("u.emblema_caller_main[clamp"), "{out}");
    }

    #[test]
    fn structs_that_multiply_past_the_limit_are_refused() {
        // Two of the next at each of thirteen levels: 8,192 floats.
        let mut source = String::from("#version 300 es\nprecision highp float;\n");
        source.push_str("struct S0 { float f; };\n");
        for level in 1..=13 {
            let inner = level - 1;
            source.push_str(&format!("struct S{level} {{ S{inner} a; S{inner} b; }};\n"));
        }
        source.push_str("uniform B { S13 items[2]; } u;\nout vec4 o;\nvoid main() {}\n");
        assert!(keep_block_arrays_live(&source)
            .unwrap_err()
            .contains("more than 4096"));
    }

    #[test]
    fn a_block_array_reads_each_instance() {
        let out = kept(
            "#version 300 es\nprecision highp float;\n\
             uniform B { float f[4]; } u[2];\n\
             out vec4 o;\nvoid main() { o = vec4(u[1].f[0]); }\n",
        );
        assert!(out.contains("u[0].f[clamp"), "{out}");
        assert!(out.contains("u[1].f[clamp"), "{out}");
    }

    #[test]
    fn comments_neither_declare_nor_hide_anything() {
        let out = kept(
            "#version 300 es\nprecision highp float;\n\
             // uniform Fake { vec4 nope[2]; };\n\
             /* void main() */\n\
             uniform B { vec4 a[2]; /* vec4 hidden[3]; */ } u;\n\
             out vec4 o;\nvoid main() { o = u.a[0]; }\n",
        );
        assert!(!out.contains("nope[clamp"), "{out}");
        assert!(!out.contains("hidden[clamp"), "{out}");
        assert!(out.contains("u.a[clamp"), "{out}");
        // The comment's `main` is text, not a name, and is kept as written.
        assert!(out.contains("/* void main() */"), "{out}");
    }

    #[test]
    fn an_integer_output_takes_its_own_type() {
        let out = kept(
            "#version 300 es\nprecision highp float;\nprecision highp int;\n\
             uniform B { int n[4]; } u;\n\
             layout(location = 0) out highp ivec4 o;\nvoid main() { o = ivec4(u.n[0]); }\n",
        );
        assert!(out.contains("emblema_keep += float(u.n[clamp"), "{out}");
        assert!(out.contains("o += ivec4(emblema_keep);"), "{out}");
    }

    #[test]
    fn a_source_that_cannot_be_kept_is_refused_with_a_reason() {
        let taken = "#version 300 es\nuniform B { vec4 a[2]; } u;\nout vec4 o;\n\
            void emblema_caller_main() {}\nvoid main() { o = u.a[0]; }\n";
        assert!(keep_block_arrays_live(taken)
            .unwrap_err()
            .contains(CALLER_MAIN));

        let no_output = "#version 300 es\nuniform B { vec4 a[2]; } u;\nvoid main() {}\n";
        assert!(keep_block_arrays_live(no_output)
            .unwrap_err()
            .contains("no fragment output"));

        let unnumbered =
            "#version 300 es\nuniform B { vec4 a[2]; } u[N];\nout vec4 o;\nvoid main() {}\n";
        assert!(keep_block_arrays_live(unnumbered)
            .unwrap_err()
            .contains("literal size"));
    }

    #[test]
    fn every_fixture_effect_is_rewritten() {
        for (name, source) in [
            ("effect", emblema_shaders::EFFECT_FS_GLSL),
            ("effect_image", emblema_shaders::EFFECT_IMAGE_FS_GLSL),
            ("effect_local", emblema_shaders::EFFECT_LOCAL_FS_GLSL),
            ("effect_mesh_uv", emblema_shaders::EFFECT_MESH_UV_FS_GLSL),
            (
                "effect_two_images",
                emblema_shaders::EFFECT_TWO_IMAGES_FS_GLSL,
            ),
            ("effect_wide", emblema_shaders::EFFECT_WIDE_FS_GLSL),
        ] {
            let out = keep_block_arrays_live(source)
                .unwrap_or_else(|e| panic!("{name}: {e}"))
                .unwrap_or_else(|| panic!("{name}: nothing kept"));
            assert!(out.contains("emblema_keep +="), "{name}: {out}");
        }
    }

    #[test]
    fn a_size_written_as_a_constant_is_used_as_written() {
        let out = kept(
            "#version 300 es\nprecision highp float;\nconst int N = 3;\n\
             uniform B { float[N + 1] f; vec2 g[N]; } u;\n\
             out vec4 o;\nvoid main() { o = vec4(u.f[0]); }\n",
        );
        assert!(
            out.contains("u.f[clamp(emblema_at, 0, (N + 1) - 1)]"),
            "{out}"
        );
        assert!(out.contains("u.g[clamp(emblema_at, 0, (N) - 1)]"), "{out}");
    }

    #[test]
    fn nesting_grows_the_source_linearly_and_is_refused_past_the_budget() {
        // Two arrays of the next at each level: the reads double per level,
        // and each names its path once.
        let nested = |levels: usize| {
            let mut source = String::from("#version 300 es\nprecision highp float;\n");
            source.push_str("struct S0 { float f; };\n");
            for level in 1..=levels {
                let inner = level - 1;
                source.push_str(&format!(
                    "struct S{level} {{ S{inner} a[2]; S{inner} b[2]; }};\n"
                ));
            }
            source.push_str(&format!(
                "uniform B {{ S{levels} x[2]; }} u;\nout vec4 o;\nvoid main() {{}}\n"
            ));
            keep_block_arrays_live(&source)
        };
        let five = nested(5).expect("rewrites").expect("kept");
        assert!(five.len() < 256 * 1024, "{} bytes", five.len());
        let refused = nested(11).unwrap_err();
        assert!(
            refused.contains("more than") && (refused.contains("KiB") || refused.contains("4096")),
            "{refused}"
        );
    }

    #[test]
    fn carriage_returns_end_lines_and_comments() {
        let out = kept(
            "#version 300 es\r// a header\rprecision highp float;\r\
             uniform B { vec4 a[4]; } u;\rout vec4 o;\rvoid main() { o = u.a[0]; }\r",
        );
        assert!(out.contains("u.a[clamp"), "{out}");
    }

    #[test]
    fn what_the_preprocessor_could_hide_is_refused() {
        let defined = "#version 300 es\n#define BLOCK uniform B { vec4 a[4]; } u;\nBLOCK\n\
            out vec4 o;\nvoid main() { o = u.a[0]; }\n";
        assert!(keep_block_arrays_live(defined)
            .unwrap_err()
            .contains("#define"));

        let conditional = "#version 300 es\n#if 0\nuniform B { vec4 a[4]; } u;\n#endif\n\
            out vec4 o;\nvoid main() { o = vec4(0.0); }\n";
        assert!(keep_block_arrays_live(conditional)
            .unwrap_err()
            .contains("#if"));

        let continued = "#version 300 es\nuniform B { vec4 a[4]; } \\\nu;\n\
            out vec4 o;\nvoid main() { o = u.a[0]; }\n";
        assert!(keep_block_arrays_live(continued)
            .unwrap_err()
            .contains("continues a line"));

        // A continued directive is one directive, and code after it is read.
        let fine = "#version 300 es\n#define SCALE \\\n  2.0\nprecision highp float;\n\
            uniform B { vec4 a[4]; } u;\nout vec4 o;\nvoid main() { o = SCALE * u.a[0]; }\n";
        assert!(kept(fine).contains("u.a[clamp"));
    }

    #[test]
    fn a_name_in_the_added_namespace_is_refused() {
        let source = "#version 300 es\nprecision highp float;\n\
            uniform B { vec4 emblema_at[4]; };\nout vec4 o;\nvoid main() { o = emblema_at[0]; }\n";
        assert!(keep_block_arrays_live(source)
            .unwrap_err()
            .contains("`emblema_at`"));
    }
}
