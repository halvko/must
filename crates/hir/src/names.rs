//! What a declaration is called in a given file. A message names a
//! declaration the way the file it squiggles in knows it (an import alias,
//! say), and a fix writes that same name, so the two agree with the source.

use base_db::{Db, SourceFile};

use crate::ItemLoc;
use crate::scopes::{Resolution, file_scope};

/// A declaration a message names, with the name the diagnostic's file
/// knows it by: its own, or the one it was imported under. The message
/// prints that name and a fix writes it; with none (the file cannot name
/// the declaration) the message falls back to the declaration's own name
/// and there is no fix.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NameInFile {
    pub decl: ItemLoc,
    pub written: Option<String>,
}

impl NameInFile {
    pub(crate) fn new(db: &dyn Db, file: SourceFile, decl: &ItemLoc) -> NameInFile {
        NameInFile {
            decl: decl.clone(),
            written: name_in_file(db, file, decl),
        }
    }
    /// The name a message prints.
    pub fn shown(&self) -> &str {
        self.written.as_deref().unwrap_or(self.decl.display_name())
    }
    /// The name a message prints, quoted, saying the declared name too when
    /// they differ, since other parts of the message (a rendered type) use
    /// it: `` `Bar` (declared as `Foo`) ``.
    pub fn introduced(&self) -> String {
        let declared = self.decl.display_name();
        match self.shown() {
            shown if shown == declared => format!("`{shown}`"),
            shown => format!("`{shown}` (declared as `{declared}`)"),
        }
    }
}

/// The name `decl` goes by in `file`: its own name when that resolves to
/// it there, else a name it was imported under (`use shapes::Point as
/// P`). None when `file` cannot name it.
pub(crate) fn name_in_file(db: &dyn Db, file: SourceFile, decl: &ItemLoc) -> Option<String> {
    let scope = file_scope(db, file);
    let names_decl = |resolution: &Resolution| match resolution {
        Resolution::Item(loc) | Resolution::TypeItem(loc) | Resolution::TraitItem(loc) => {
            loc == decl
        }
        _ => false,
    };
    let own = decl.display_name();
    if scope.resolve(own).as_ref().is_some_and(names_decl) {
        return Some(own.to_owned());
    }
    (scope.iter())
        .filter(|(_, resolution)| names_decl(resolution))
        .map(|(name, _)| name.to_owned())
        .min()
}
