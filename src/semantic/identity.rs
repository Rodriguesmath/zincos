use std::collections::{HashMap, HashSet};
use std::fmt;

#[derive(Copy, Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct RepoId(pub u32);

#[derive(Copy, Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct FileId(pub u32);

#[derive(Copy, Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct StringId(pub u32);

#[derive(Copy, Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct SymbolId(pub u32);

#[repr(u8)]
#[derive(Copy, Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum SemanticSymbolKind {
    Module = 1,
    Struct = 2,
    Enum = 3,
    Trait = 4,
    TypeAlias = 5,
    Impl = 6,
    TraitImpl = 7,
    Function = 8,
    TraitMethod = 9,
    ImplMethod = 10,
    TraitImplMethod = 11,
    Const = 12,
    Static = 13,
    Macro = 14,
    Field = 15,
}

impl SemanticSymbolKind {
    pub fn from_u8(v: u8) -> Option<Self> {
        match v {
            1 => Some(Self::Module),
            2 => Some(Self::Struct),
            3 => Some(Self::Enum),
            4 => Some(Self::Trait),
            5 => Some(Self::TypeAlias),
            6 => Some(Self::Impl),
            7 => Some(Self::TraitImpl),
            8 => Some(Self::Function),
            9 => Some(Self::TraitMethod),
            10 => Some(Self::ImplMethod),
            11 => Some(Self::TraitImplMethod),
            12 => Some(Self::Const),
            13 => Some(Self::Static),
            14 => Some(Self::Macro),
            15 => Some(Self::Field),
            _ => None,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Module => "mod",
            Self::Struct => "struct",
            Self::Enum => "enum",
            Self::Trait => "trait",
            Self::TypeAlias => "type",
            Self::Impl => "impl",
            Self::TraitImpl => "trait_impl",
            Self::Function => "fn",
            Self::TraitMethod => "trait_method",
            Self::ImplMethod => "impl_method",
            Self::TraitImplMethod => "trait_impl_method",
            Self::Const => "const",
            Self::Static => "static",
            Self::Macro => "macro",
            Self::Field => "field",
        }
    }
}

impl fmt::Display for SemanticSymbolKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

pub const SYM_FLAG_DECL_ONLY: u16 = 1 << 0;
pub const SYM_FLAG_HAS_DEFAULT_BODY: u16 = 1 << 1;
pub const SYM_FLAG_IS_IMPL: u16 = 1 << 2;
pub const SYM_FLAG_IS_TRAIT_IMPL: u16 = 1 << 3;

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct SymbolIdentity {
    pub repo_id: RepoId,
    pub file_id: FileId,
    pub module_path: StringId,
    pub owner: Option<SymbolId>,
    pub name: StringId,
    pub kind: SemanticSymbolKind,
    pub declaration_start: u32,
    pub disambiguator: u32,
    pub flags: u16,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FileRecord {
    pub file_id: FileId,
    pub rel_path: StringId,
    pub content_hash: u64,
    pub file_len: u64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SemanticSymbolTable {
    pub schema_version: u16,
    pub repo_key: String,
    pub strings: Vec<String>,
    pub files: Vec<FileRecord>,
    pub symbols: Vec<SymbolIdentity>,
}

impl SemanticSymbolTable {
    pub fn str(&self, id: StringId) -> &str {
        self.strings
            .get(id.0 as usize)
            .map(String::as_str)
            .unwrap_or("")
    }

    pub fn file_path(&self, id: FileId) -> &str {
        let Some(rec) = self.files.get(id.0 as usize) else {
            return "";
        };
        if rec.file_id == id {
            return self.str(rec.rel_path);
        }
        self.files
            .iter()
            .find(|f| f.file_id == id)
            .map(|f| self.str(f.rel_path))
            .unwrap_or("")
    }

    pub fn symbol(&self, id: SymbolId) -> Option<&SymbolIdentity> {
        self.symbols.get(id.0 as usize)
    }

    pub fn canonical_key(&self, id: SymbolId) -> String {
        let Some(sym) = self.symbol(id) else {
            return String::new();
        };
        let mut chain: Vec<String> = Vec::new();
        let mut cur = sym.owner;
        let mut seen = HashSet::new();
        while let Some(oid) = cur {
            if !seen.insert(oid) {
                break;
            }
            let Some(osym) = self.symbol(oid) else {
                break;
            };
            if osym.disambiguator > 0 {
                chain.push(format!("{}#{}", self.str(osym.name), osym.disambiguator));
            } else {
                chain.push(self.str(osym.name).to_string());
            }
            cur = osym.owner;
        }
        chain.reverse();
        let owner_chain = chain.join("::");
        format!(
            "{}::{}::{}::{}::{}::{}@{}#{}",
            self.repo_key,
            self.file_path(sym.file_id),
            self.str(sym.module_path),
            owner_chain,
            sym.kind.as_str(),
            self.str(sym.name),
            sym.declaration_start,
            sym.disambiguator
        )
    }

    pub fn find_by_name(&self, name: &str) -> Vec<SymbolId> {
        self.symbols
            .iter()
            .enumerate()
            .filter(|(_, s)| self.str(s.name) == name)
            .map(|(i, _)| SymbolId(i as u32))
            .collect()
    }

    pub fn find_by_file(&self, rel_path: &str) -> Vec<SymbolId> {
        let Some(file_id) = self
            .files
            .iter()
            .find(|f| self.str(f.rel_path) == rel_path)
            .map(|f| f.file_id)
        else {
            return Vec::new();
        };
        self.symbols
            .iter()
            .enumerate()
            .filter(|(_, s)| s.file_id == file_id)
            .map(|(i, _)| SymbolId(i as u32))
            .collect()
    }

    pub fn verify_no_collisions(&self) -> Result<(), String> {
        let n_str = self.strings.len();
        let n_sym = self.symbols.len();
        let mut file_ids = HashSet::with_capacity(self.files.len());
        for (idx, f) in self.files.iter().enumerate() {
            if f.rel_path.0 as usize >= n_str {
                return Err(format!(
                    "file[{idx}] rel_path StringId({}) out of bounds ({n_str})",
                    f.rel_path.0
                ));
            }
            if !file_ids.insert(f.file_id) {
                return Err(format!("duplicate FileId({})", f.file_id.0));
            }
        }

        type IdentityTuple = (
            RepoId,
            FileId,
            StringId,
            Option<SymbolId>,
            SemanticSymbolKind,
            StringId,
            u32,
        );
        let mut tuples: HashMap<IdentityTuple, SymbolId> = HashMap::with_capacity(n_sym);
        let mut keys: HashMap<String, SymbolId> = HashMap::with_capacity(n_sym);

        for (i, sym) in self.symbols.iter().enumerate() {
            let sid = SymbolId(i as u32);
            if !file_ids.contains(&sym.file_id) {
                return Err(format!(
                    "symbol[{i}] references unknown FileId({})",
                    sym.file_id.0
                ));
            }
            if sym.module_path.0 as usize >= n_str {
                return Err(format!(
                    "symbol[{i}] module_path StringId({}) out of bounds ({n_str})",
                    sym.module_path.0
                ));
            }
            if sym.name.0 as usize >= n_str {
                return Err(format!(
                    "symbol[{i}] name StringId({}) out of bounds ({n_str})",
                    sym.name.0
                ));
            }
            if let Some(oid) = sym.owner {
                if oid.0 as usize >= n_sym {
                    return Err(format!(
                        "symbol[{i}] owner SymbolId({}) out of bounds ({n_sym})",
                        oid.0
                    ));
                }
                if oid == sid {
                    return Err(format!("symbol[{i}] owns itself"));
                }
                let mut cur = Some(oid);
                let mut visited = HashSet::new();
                while let Some(c) = cur {
                    if c == sid || !visited.insert(c) {
                        return Err(format!("symbol[{i}] has cyclic owner chain"));
                    }
                    cur = self.symbols.get(c.0 as usize).and_then(|s| s.owner);
                }
            }

            let tuple = (
                sym.repo_id,
                sym.file_id,
                sym.module_path,
                sym.owner,
                sym.kind,
                sym.name,
                sym.disambiguator,
            );
            if let Some(prev) = tuples.insert(tuple, sid) {
                return Err(format!(
                    "identity tuple collision between symbol[{}] and symbol[{}]",
                    prev.0, sid.0
                ));
            }

            let key = self.canonical_key(sid);
            if let Some(prev) = keys.insert(key.clone(), sid) {
                return Err(format!(
                    "canonical_key collision '{key}' between symbol[{}] and symbol[{}]",
                    prev.0, sid.0
                ));
            }
        }
        Ok(())
    }
}
