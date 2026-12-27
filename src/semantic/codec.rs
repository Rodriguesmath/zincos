use super::edges::{
    AnalysisScope, EdgeKind, EvidenceKind, Provenance, ResolutionKind, SemanticEdge, SemanticGraph,
    SourceLocation, UnresolvedRef,
};
use super::identity::{
    FileId, FileRecord, RepoId, SemanticSymbolKind, SemanticSymbolTable, StringId, SymbolId,
    SymbolIdentity,
};
use std::fmt;
use std::fs::{self, File};
use std::io::{ErrorKind, Read, Write};
use std::path::Path;

pub const SEM_MAGIC: &[u8; 6] = b"ZSEM1\0";
pub const SEM_SCHEMA_VER_V1: u16 = 1;
pub const SEM_SCHEMA_VER: u16 = 2;

const OWNER_NONE: u32 = u32::MAX;
const MIN_PROVENANCE_BYTES: usize = 31;
const MIN_EDGE_BYTES: usize = 11 + MIN_PROVENANCE_BYTES; // 42
const MIN_UNRESOLVED_BYTES: usize = 14 + MIN_PROVENANCE_BYTES; // 45

#[derive(Debug)]
pub enum CompatibilityStatus {
    Current(u16),
    UpgradeRequired { found: u16, expected: u16 },
    DowngradeIncompatible { found: u16, expected: u16 },
    Invalid(CodecError),
}

#[derive(Debug)]
pub enum FileCompatibility {
    Missing,
    Status(CompatibilityStatus),
    Io(std::io::Error),
}

pub fn check_compat(bytes: &[u8]) -> CompatibilityStatus {
    let header_len = SEM_MAGIC.len() + 2;
    if bytes.len() < header_len {
        return CompatibilityStatus::Invalid(CodecError::Truncated);
    }
    if &bytes[..SEM_MAGIC.len()] != SEM_MAGIC {
        return CompatibilityStatus::Invalid(CodecError::BadMagic);
    }
    let found = u16::from_le_bytes([bytes[SEM_MAGIC.len()], bytes[SEM_MAGIC.len() + 1]]);
    if found == SEM_SCHEMA_VER {
        CompatibilityStatus::Current(found)
    } else if found < SEM_SCHEMA_VER {
        CompatibilityStatus::UpgradeRequired {
            found,
            expected: SEM_SCHEMA_VER,
        }
    } else {
        CompatibilityStatus::DowngradeIncompatible {
            found,
            expected: SEM_SCHEMA_VER,
        }
    }
}

pub fn check_file_compat(path: &Path) -> FileCompatibility {
    let mut f = match File::open(path) {
        Ok(f) => f,
        Err(e) if e.kind() == ErrorKind::NotFound => return FileCompatibility::Missing,
        Err(e) => return FileCompatibility::Io(e),
    };
    let mut buf = [0u8; 8];
    let mut filled = 0usize;
    while filled < buf.len() {
        match f.read(&mut buf[filled..]) {
            Ok(0) => break,
            Ok(n) => filled += n,
            Err(e) if e.kind() == ErrorKind::Interrupted => continue,
            Err(e) => return FileCompatibility::Io(e),
        }
    }
    FileCompatibility::Status(check_compat(&buf[..filled]))
}

#[derive(Debug)]
pub enum CodecError {
    BadMagic,
    UnsupportedVersion { found: u16, expected: u16 },
    Truncated,
    CorruptData(&'static str),
    Io(std::io::Error),
}

impl fmt::Display for CodecError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::BadMagic => f.write_str("invalid ZSEM1 magic header"),
            Self::UnsupportedVersion { found, expected } => {
                write!(f, "unsupported ZSEM1 version {found} (expected {expected})")
            }
            Self::Truncated => f.write_str("truncated ZSEM1 data"),
            Self::CorruptData(msg) => write!(f, "corrupt ZSEM1 data: {msg}"),
            Self::Io(e) => write!(f, "io error: {e}"),
        }
    }
}

impl std::error::Error for CodecError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Io(e) => Some(e),
            _ => None,
        }
    }
}

impl From<std::io::Error> for CodecError {
    fn from(err: std::io::Error) -> Self {
        Self::Io(err)
    }
}

struct Reader<'a> {
    bytes: &'a [u8],
    pos: usize,
}

impl<'a> Reader<'a> {
    fn new(bytes: &'a [u8]) -> Self {
        Self { bytes, pos: 0 }
    }

    fn take(&mut self, n: usize) -> Result<&'a [u8], CodecError> {
        let end = self.pos.checked_add(n).ok_or(CodecError::Truncated)?;
        if end > self.bytes.len() {
            return Err(CodecError::Truncated);
        }
        let slice = &self.bytes[self.pos..end];
        self.pos = end;
        Ok(slice)
    }

    fn read_u8(&mut self) -> Result<u8, CodecError> {
        Ok(self.take(1)?[0])
    }

    fn read_u16(&mut self) -> Result<u16, CodecError> {
        let b = self.take(2)?;
        Ok(u16::from_le_bytes([b[0], b[1]]))
    }

    fn read_u32(&mut self) -> Result<u32, CodecError> {
        let b = self.take(4)?;
        Ok(u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
    }

    fn read_u64(&mut self) -> Result<u64, CodecError> {
        let b = self.take(8)?;
        Ok(u64::from_le_bytes([
            b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7],
        ]))
    }

    fn read_string(&mut self) -> Result<String, CodecError> {
        let len = self.read_u32()? as usize;
        let raw = self.take(len)?;
        std::str::from_utf8(raw)
            .map(str::to_string)
            .map_err(|_| CodecError::CorruptData("invalid UTF-8 string"))
    }
}

fn push_string(buf: &mut Vec<u8>, s: &str) {
    buf.extend_from_slice(&(s.len() as u32).to_le_bytes());
    buf.extend_from_slice(s.as_bytes());
}

fn encode_table_body(buf: &mut Vec<u8>, table: &SemanticSymbolTable) {
    push_string(buf, &table.repo_key);

    buf.extend_from_slice(&(table.strings.len() as u32).to_le_bytes());
    for s in &table.strings {
        push_string(buf, s);
    }

    buf.extend_from_slice(&(table.files.len() as u32).to_le_bytes());
    for f in &table.files {
        buf.extend_from_slice(&f.file_id.0.to_le_bytes());
        buf.extend_from_slice(&f.rel_path.0.to_le_bytes());
        buf.extend_from_slice(&f.content_hash.to_le_bytes());
        buf.extend_from_slice(&f.file_len.to_le_bytes());
    }

    buf.extend_from_slice(&(table.symbols.len() as u32).to_le_bytes());
    for sym in &table.symbols {
        buf.extend_from_slice(&sym.repo_id.0.to_le_bytes());
        buf.extend_from_slice(&sym.file_id.0.to_le_bytes());
        buf.extend_from_slice(&sym.module_path.0.to_le_bytes());
        let owner = sym.owner.map(|id| id.0).unwrap_or(OWNER_NONE);
        buf.extend_from_slice(&owner.to_le_bytes());
        buf.extend_from_slice(&sym.name.0.to_le_bytes());
        buf.push(sym.kind as u8);
        buf.extend_from_slice(&sym.declaration_start.to_le_bytes());
        buf.extend_from_slice(&sym.disambiguator.to_le_bytes());
        buf.extend_from_slice(&sym.flags.to_le_bytes());
    }
}

fn push_provenance(buf: &mut Vec<u8>, prov: &Provenance) {
    buf.extend_from_slice(&prov.location.file_id.0.to_le_bytes());
    buf.extend_from_slice(&prov.location.line.to_le_bytes());
    buf.extend_from_slice(&prov.location.end_line.to_le_bytes());
    buf.extend_from_slice(&prov.extraction_rule.0.to_le_bytes());
    buf.extend_from_slice(&prov.resolution_rule.0.to_le_bytes());
    buf.push(prov.scope as u8);
    buf.extend_from_slice(&prov.reason.0.to_le_bytes());
    buf.extend_from_slice(&prov.schema_version.to_le_bytes());
    buf.extend_from_slice(&(prov.alternative_targets.len() as u32).to_le_bytes());
    for sid in &prov.alternative_targets {
        buf.extend_from_slice(&sid.0.to_le_bytes());
    }
}

fn read_symbol_id_vec(r: &mut Reader<'_>) -> Result<Vec<SymbolId>, CodecError> {
    let n = r.read_u32()? as usize;
    let remaining = r.bytes.len().saturating_sub(r.pos);
    if n > remaining / 4 {
        return Err(CodecError::Truncated);
    }
    let mut out = Vec::with_capacity(n);
    for _ in 0..n {
        out.push(SymbolId(r.read_u32()?));
    }
    Ok(out)
}

fn read_provenance(r: &mut Reader<'_>) -> Result<Provenance, CodecError> {
    let file_id = FileId(r.read_u32()?);
    let line = r.read_u32()?;
    let end_line = r.read_u32()?;
    let extraction_rule = StringId(r.read_u32()?);
    let resolution_rule = StringId(r.read_u32()?);
    let scope_raw = r.read_u8()?;
    let scope = AnalysisScope::from_u8(scope_raw)
        .ok_or(CodecError::CorruptData("invalid analysis scope"))?;
    let reason = StringId(r.read_u32()?);
    let schema_version = r.read_u16()?;
    let alternative_targets = read_symbol_id_vec(r)?;
    Ok(Provenance {
        location: SourceLocation {
            file_id,
            line,
            end_line,
        },
        extraction_rule,
        resolution_rule,
        scope,
        reason,
        schema_version,
        alternative_targets,
    })
}

pub fn encode(table: &SemanticSymbolTable) -> Vec<u8> {
    let mut buf = Vec::with_capacity(
        64 + table.strings.len() * 16 + table.files.len() * 24 + table.symbols.len() * 31,
    );
    buf.extend_from_slice(SEM_MAGIC);
    buf.extend_from_slice(&table.schema_version.to_le_bytes());
    encode_table_body(&mut buf, table);
    buf
}

pub fn encode_graph(graph: &SemanticGraph) -> Vec<u8> {
    let table = &graph.table;
    let mut buf = Vec::with_capacity(
        64 + table.strings.len() * 16
            + table.files.len() * 24
            + table.symbols.len() * 31
            + graph.edges.len() * MIN_EDGE_BYTES
            + graph.unresolved.len() * MIN_UNRESOLVED_BYTES,
    );
    buf.extend_from_slice(SEM_MAGIC);
    buf.extend_from_slice(&table.schema_version.to_le_bytes());
    encode_table_body(&mut buf, table);

    buf.extend_from_slice(&(graph.edges.len() as u32).to_le_bytes());
    for edge in &graph.edges {
        buf.extend_from_slice(&edge.source.0.to_le_bytes());
        buf.extend_from_slice(&edge.target.0.to_le_bytes());
        buf.push(edge.relation as u8);
        buf.push(edge.evidence as u8);
        buf.push(edge.resolution as u8);
        push_provenance(&mut buf, &edge.provenance);
    }

    buf.extend_from_slice(&(graph.unresolved.len() as u32).to_le_bytes());
    for uref in &graph.unresolved {
        buf.extend_from_slice(&uref.source.0.to_le_bytes());
        buf.push(uref.relation as u8);
        buf.extend_from_slice(&uref.raw_target.0.to_le_bytes());
        buf.push(uref.resolution as u8);
        push_provenance(&mut buf, &uref.provenance);
        buf.extend_from_slice(&(uref.candidate_targets.len() as u32).to_le_bytes());
        for sid in &uref.candidate_targets {
            buf.extend_from_slice(&sid.0.to_le_bytes());
        }
    }

    buf
}

fn decode_table_body(
    r: &mut Reader<'_>,
    schema_version: u16,
) -> Result<SemanticSymbolTable, CodecError> {
    let repo_key = r.read_string()?;

    let n_strings = r.read_u32()? as usize;
    let remaining = r.bytes.len().saturating_sub(r.pos);
    if n_strings > remaining / 4 {
        return Err(CodecError::Truncated);
    }
    let mut strings = Vec::with_capacity(n_strings);
    for _ in 0..n_strings {
        strings.push(r.read_string()?);
    }

    let n_files = r.read_u32()? as usize;
    let remaining = r.bytes.len().saturating_sub(r.pos);
    if n_files > remaining / 24 {
        return Err(CodecError::Truncated);
    }
    let mut files = Vec::with_capacity(n_files);
    let mut file_id_set = std::collections::HashSet::with_capacity(n_files);
    for _ in 0..n_files {
        let file_id = FileId(r.read_u32()?);
        let rel_path = StringId(r.read_u32()?);
        let content_hash = r.read_u64()?;
        let file_len = r.read_u64()?;
        if rel_path.0 as usize >= strings.len() {
            return Err(CodecError::CorruptData("file rel_path out of bounds"));
        }
        if !file_id_set.insert(file_id) {
            return Err(CodecError::CorruptData("duplicate file_id"));
        }
        files.push(FileRecord {
            file_id,
            rel_path,
            content_hash,
            file_len,
        });
    }

    let n_symbols = r.read_u32()? as usize;
    let remaining = r.bytes.len().saturating_sub(r.pos);
    if n_symbols > remaining / 31 {
        return Err(CodecError::Truncated);
    }
    let mut symbols = Vec::with_capacity(n_symbols);
    for _ in 0..n_symbols {
        let repo_id = RepoId(r.read_u32()?);
        let file_id = FileId(r.read_u32()?);
        let module_path = StringId(r.read_u32()?);
        let owner_raw = r.read_u32()?;
        let owner = if owner_raw == OWNER_NONE {
            None
        } else {
            Some(SymbolId(owner_raw))
        };
        let name = StringId(r.read_u32()?);
        let kind_raw = r.read_u8()?;
        let kind = SemanticSymbolKind::from_u8(kind_raw)
            .ok_or(CodecError::CorruptData("invalid symbol kind"))?;
        let declaration_start = r.read_u32()?;
        let disambiguator = r.read_u32()?;
        let flags = r.read_u16()?;

        if !file_id_set.contains(&file_id) {
            return Err(CodecError::CorruptData("symbol file_id not found"));
        }
        if module_path.0 as usize >= strings.len() {
            return Err(CodecError::CorruptData("symbol module_path out of bounds"));
        }
        if name.0 as usize >= strings.len() {
            return Err(CodecError::CorruptData("symbol name out of bounds"));
        }
        if let Some(oid) = owner {
            if oid.0 as usize >= n_symbols {
                return Err(CodecError::CorruptData("symbol owner out of bounds"));
            }
        }
        symbols.push(SymbolIdentity {
            repo_id,
            file_id,
            module_path,
            owner,
            name,
            kind,
            declaration_start,
            disambiguator,
            flags,
        });
    }

    // Reject cyclic owner chains in O(N) time.
    let mut visit_state = vec![0u8; symbols.len()];
    let mut stack = Vec::new();
    for start in 0..symbols.len() {
        if visit_state[start] != 0 {
            continue;
        }
        stack.clear();
        let mut cur = Some(start);
        while let Some(idx) = cur {
            match visit_state[idx] {
                0 => {
                    visit_state[idx] = 1;
                    stack.push(idx);
                    cur = symbols[idx].owner.map(|o| o.0 as usize);
                }
                1 => return Err(CodecError::CorruptData("cyclic symbol owner")),
                _ => break,
            }
        }
        for idx in &stack {
            visit_state[*idx] = 2;
        }
    }

    Ok(SemanticSymbolTable {
        schema_version,
        repo_key,
        strings,
        files,
        symbols,
    })
}

pub fn decode(bytes: &[u8]) -> Result<SemanticSymbolTable, CodecError> {
    let mut r = Reader::new(bytes);
    let magic = r.take(SEM_MAGIC.len())?;
    if magic != SEM_MAGIC {
        return Err(CodecError::BadMagic);
    }
    let schema_version = r.read_u16()?;
    if schema_version != SEM_SCHEMA_VER_V1 {
        return Err(CodecError::UnsupportedVersion {
            found: schema_version,
            expected: SEM_SCHEMA_VER_V1,
        });
    }
    let table = decode_table_body(&mut r, schema_version)?;
    if r.pos != r.bytes.len() {
        return Err(CodecError::CorruptData("trailing bytes after ZSEM1 table"));
    }
    Ok(table)
}

pub fn decode_graph(bytes: &[u8]) -> Result<SemanticGraph, CodecError> {
    let mut r = Reader::new(bytes);
    let magic = r.take(SEM_MAGIC.len())?;
    if magic != SEM_MAGIC {
        return Err(CodecError::BadMagic);
    }
    let schema_version = r.read_u16()?;
    if schema_version != SEM_SCHEMA_VER {
        return Err(CodecError::UnsupportedVersion {
            found: schema_version,
            expected: SEM_SCHEMA_VER,
        });
    }
    let table = decode_table_body(&mut r, schema_version)?;

    let n_edges = r.read_u32()? as usize;
    let remaining = r.bytes.len().saturating_sub(r.pos);
    if n_edges > remaining / MIN_EDGE_BYTES {
        return Err(CodecError::Truncated);
    }
    let mut edges = Vec::with_capacity(n_edges);
    for _ in 0..n_edges {
        let source = SymbolId(r.read_u32()?);
        let target = SymbolId(r.read_u32()?);
        let relation =
            EdgeKind::from_u8(r.read_u8()?).ok_or(CodecError::CorruptData("invalid edge kind"))?;
        let evidence = EvidenceKind::from_u8(r.read_u8()?)
            .ok_or(CodecError::CorruptData("invalid evidence kind"))?;
        let resolution = ResolutionKind::from_u8(r.read_u8()?)
            .ok_or(CodecError::CorruptData("invalid resolution kind"))?;
        let provenance = read_provenance(&mut r)?;
        edges.push(SemanticEdge {
            source,
            target,
            relation,
            evidence,
            resolution,
            provenance,
        });
    }

    let n_unresolved = r.read_u32()? as usize;
    let remaining = r.bytes.len().saturating_sub(r.pos);
    if n_unresolved > remaining / MIN_UNRESOLVED_BYTES {
        return Err(CodecError::Truncated);
    }
    let mut unresolved = Vec::with_capacity(n_unresolved);
    for _ in 0..n_unresolved {
        let source = SymbolId(r.read_u32()?);
        let relation = EdgeKind::from_u8(r.read_u8()?)
            .ok_or(CodecError::CorruptData("invalid unresolved edge kind"))?;
        let raw_target = StringId(r.read_u32()?);
        let resolution = ResolutionKind::from_u8(r.read_u8()?).ok_or(CodecError::CorruptData(
            "invalid unresolved resolution kind",
        ))?;
        let provenance = read_provenance(&mut r)?;
        let candidate_targets = read_symbol_id_vec(&mut r)?;
        unresolved.push(UnresolvedRef {
            source,
            relation,
            raw_target,
            resolution,
            provenance,
            candidate_targets,
        });
    }

    if r.pos != r.bytes.len() {
        return Err(CodecError::CorruptData("trailing bytes after ZSEM2 graph"));
    }

    let graph = SemanticGraph {
        table,
        edges,
        unresolved,
        cached_rust_meta: Vec::new(),
        cached_c_meta: Vec::new(),
        cached_generic_meta: Vec::new(),
    };
    graph
        .validate()
        .map_err(|_| CodecError::CorruptData("graph invariant validation failed"))?;
    Ok(graph)
}

fn write_atomic(bytes: &[u8], path: &Path) -> Result<(), CodecError> {
    if let Some(parent) = path.parent() {
        if !parent.as_os_str().is_empty() {
            fs::create_dir_all(parent)?;
        }
    }
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let tmp_name = format!(
        ".{}.tmp.{}.{}",
        path.file_name().and_then(|s| s.to_str()).unwrap_or("sem"),
        std::process::id(),
        nanos
    );
    let tmp_path = match path.parent() {
        Some(p) if !p.as_os_str().is_empty() => p.join(tmp_name),
        _ => std::path::PathBuf::from(tmp_name),
    };
    {
        let mut f = File::create(&tmp_path)?;
        f.write_all(bytes)?;
        f.sync_all()?;
    }
    if let Err(e) = fs::rename(&tmp_path, path) {
        let _ = fs::remove_file(&tmp_path);
        return Err(CodecError::Io(e));
    }
    Ok(())
}

pub fn save_atomic(table: &SemanticSymbolTable, path: &Path) -> Result<(), CodecError> {
    let bytes = encode(table);
    write_atomic(&bytes, path)
}

pub fn load(path: &Path) -> Result<SemanticSymbolTable, CodecError> {
    let bytes = fs::read(path)?;
    decode(&bytes)
}

pub fn save_graph_atomic(graph: &SemanticGraph, path: &Path) -> Result<(), CodecError> {
    let bytes = encode_graph(graph);
    write_atomic(&bytes, path)
}

pub fn load_graph(path: &Path) -> Result<SemanticGraph, CodecError> {
    let bytes = fs::read(path)?;
    decode_graph(&bytes)
}
