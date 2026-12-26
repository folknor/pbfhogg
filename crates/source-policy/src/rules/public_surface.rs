//! The public surface of the library: what a consumer can name, and by which
//! path. The rule holds that every item has at most one (ADR-0012).
//!
//! The walk starts at `crates/lib/src/lib.rs` and follows public modules and
//! `pub use` trees to the items that define the names, through whatever `use`
//! items lie between. Hidden items (`#[doc(hidden)]`) and items behind any
//! `cfg` are walked like the rest: a hidden path is one a program can use. A
//! name can have several definitions, for several platforms say, which count
//! as one item at one path.
//!
//! What a public name depends on and the walk cannot follow is refused: a
//! glob, a module with `#[path]`, the re-export of a whole module (its items
//! would have a second path) or of another crate's item, a name it finds
//! nowhere. In a private import such shapes are of no interest.
//!
//! [`operations`] tells the library's operations from its other public
//! functions, and [`methods`] finds the public methods that take a host, both for
//! the `cancel_sweeps` rule.
//!
//! Outside the promise: items that a macro makes (the records of the geocode
//! format are some), a public item that no path reaches, whether the types in a
//! public signature can be named, and what rustdoc shows. Of methods it knows
//! those alone that [`methods`] finds.

use std::collections::{BTreeMap, BTreeSet};
use std::rc::Rc;

use syn::visit::{self, Visit};
use syn::{Attribute, FnArg, Item, Signature, Type, UseTree, Visibility};

use super::test_modules::redirects;
use crate::Corpus;

const ROOT: &str = "crates/lib/src/lib.rs";
const SOURCES: &str = "crates/lib/src/";

pub fn errors(corpus: &Corpus) -> Vec<String> {
    let surface = Surface::of(corpus);
    let mut found = surface.errors;
    for (item, paths) in &surface.exposed {
        if paths.len() > 1 {
            let paths: Vec<_> = paths.iter().map(String::as_str).collect();
            found.push(format!(
                "{}:{}: `{}` has {} public paths, not one: {}",
                item.file,
                item.line,
                item.name,
                paths.len(),
                paths.join(", ")
            ));
        }
    }
    found
}

/// The public path of every operation: a free function that takes the host it
/// runs under as `&Host`, which ADR-0012 prescribes.
///
/// A signature that mentions `Host` in another way is refused, and so is
/// another name for `Host` anywhere in the library, so that an operation does not
/// pass for a parser.
pub fn operations(corpus: &Corpus) -> Result<BTreeSet<String>, Vec<String>> {
    let surface = Surface::of(corpus);
    let mut errors = surface.errors;
    let mut kinds: BTreeMap<&String, BTreeSet<bool>> = BTreeMap::new();
    for (item, paths) in &surface.exposed {
        let Some(takes_host) = item.takes_host else {
            continue;
        };
        match takes_host {
            Ok(takes) => {
                for path in paths {
                    kinds.entry(path).or_default().insert(takes);
                }
            }
            Err(()) => errors.push(format!(
                "{}:{}: `{}` mentions `Host` in its signature otherwise than as a `&Host` \
                 parameter; an operation takes its host as `&Host`",
                item.file, item.line, item.name
            )),
        }
    }
    for (file, source) in &corpus.files {
        if !file.starts_with(SOURCES) {
            continue;
        }
        match syn::parse_file(&source.text) {
            Ok(parsed) if renames_host(&parsed.items) => {
                errors.push(format!("{file}: gives `Host` another name"));
            }
            Ok(_) => {}
            Err(error) => errors.push(format!("{file} does not parse: {error}")),
        }
    }
    let mut out = BTreeSet::new();
    for (path, kinds) in kinds {
        if kinds.len() > 1 {
            errors.push(format!(
                "`{path}` takes a host in some builds and none in others"
            ));
        }
        if kinds.contains(&true) {
            out.insert(path.clone());
        }
    }
    if errors.is_empty() {
        Ok(out)
    } else {
        Err(errors)
    }
}

/// The public path of every public method, or function of a type, that takes a
/// `&Host`, on a type a program can name: `scratch::RunScratch::create`.
///
/// The impls are looked for in every file, since they need not stand beside the
/// type. Methods of one name on different forms of a generic type count as one.
/// Outside: the methods of `Host` itself, those of a trait, and what only a
/// build for tests has.
pub fn methods(corpus: &Corpus) -> Result<BTreeSet<String>, Vec<String>> {
    let mut surface = Surface::of(corpus);
    let mut errors = std::mem::take(&mut surface.errors);
    let mut out = BTreeSet::new();
    for (file, source) in &corpus.files {
        if !file.starts_with(SOURCES) {
            continue;
        }
        let parsed = match syn::parse_file(&source.text) {
            Ok(parsed) => parsed,
            Err(error) => {
                errors.push(format!("{file} does not parse: {error}"));
                continue;
            }
        };
        let module = Module {
            file: file.clone(),
            inline: Vec::new(),
        };
        let mut impls = Vec::new();
        inherent_impls(&module, &parsed.items, &mut impls);
        for (module, block) in impls {
            for method in &block.items {
                let syn::ImplItem::Fn(method) = method else {
                    continue;
                };
                if !matches!(method.vis, Visibility::Public(_))
                    || is_for_tests(&method.attrs)
                    || takes_host(&method.sig) == Ok(false)
                {
                    continue;
                }
                let line = method.sig.ident.span().start().line;
                match surface.paths_of(&module, &block.self_ty) {
                    Ok(paths) if paths == ["host::Host"] => {}
                    Ok(paths) => {
                        if !paths.is_empty() && takes_host(&method.sig).is_err() {
                            errors.push(format!(
                                "{file}:{line}: `{}` mentions `Host` in its signature otherwise \
                                 than as a `&Host` parameter",
                                method.sig.ident
                            ));
                        }
                        for path in paths {
                            out.insert(format!("{path}::{}", method.sig.ident));
                        }
                    }
                    Err(error) => errors.push(format!(
                        "{file}:{line}: the type of `{}`, which mentions `Host`: {error}",
                        method.sig.ident
                    )),
                }
            }
        }
    }
    if errors.is_empty() {
        Ok(out)
    } else {
        Err(errors)
    }
}

/// The impl blocks without a trait among `items`, and in the inline modules
/// there, each with its module.
fn inherent_impls<'a>(
    module: &Module,
    items: &'a [Item],
    out: &mut Vec<(Module, &'a syn::ItemImpl)>,
) {
    for item in items {
        match item {
            Item::Impl(block) if block.trait_.is_none() && !is_for_tests(&block.attrs) => {
                out.push((module.clone(), block));
            }
            Item::Mod(inner) if !is_for_tests(&inner.attrs) => {
                if let Some((_, items)) = &inner.content {
                    let mut module = module.clone();
                    module.inline.push(inner.ident.to_string());
                    inherent_impls(&module, items, out);
                }
            }
            _ => {}
        }
    }
}

/// One definition of an item.
#[derive(Clone, PartialEq, Eq, PartialOrd, Ord)]
struct Definition {
    file: String,
    line: usize,
    name: String,
    /// For a function: whether it takes a `&Host`, or that its signature is
    /// none this reads.
    takes_host: Option<Result<bool, ()>>,
    /// Whether it is another name for a type.
    alias: bool,
}

/// A module: its file, and the inline modules inside it that lead there.
#[derive(Clone, PartialEq, Eq, PartialOrd, Ord)]
struct Module {
    file: String,
    inline: Vec<String>,
}

enum Target {
    Item(Definition),
    Module(Module),
}

struct Surface<'c> {
    corpus: &'c Corpus,
    parsed: BTreeMap<String, Rc<syn::File>>,
    /// The public paths of every definition.
    exposed: BTreeMap<Definition, BTreeSet<String>>,
    errors: Vec<String>,
}

impl<'c> Surface<'c> {
    fn of(corpus: &'c Corpus) -> Self {
        let mut surface = Self {
            corpus,
            parsed: BTreeMap::new(),
            exposed: BTreeMap::new(),
            errors: Vec::new(),
        };
        surface.walk(&root(), "");
        surface
    }

    /// The items of `module`.
    fn items(&mut self, module: &Module) -> Result<Vec<Item>, String> {
        let file = match self.parsed.get(&module.file) {
            Some(file) => Rc::clone(file),
            None => {
                let source = self
                    .corpus
                    .files
                    .get(&module.file)
                    .ok_or_else(|| format!("{} is missing", module.file))?;
                let file = syn::parse_file(&source.text)
                    .map_err(|e| format!("{} does not parse: {e}", module.file))?;
                let file = Rc::new(file);
                self.parsed.insert(module.file.clone(), Rc::clone(&file));
                file
            }
        };
        let mut items = &file.items;
        for name in &module.inline {
            items = items
                .iter()
                .find_map(|item| match item {
                    Item::Mod(m) if m.ident == name => m.content.as_ref().map(|(_, items)| items),
                    _ => None,
                })
                .ok_or_else(|| format!("{}: no inline module `{name}`", module.file))?;
        }
        Ok(items
            .iter()
            .filter(|item| !is_test(attrs(item)))
            .cloned()
            .collect())
    }

    fn walk(&mut self, module: &Module, path: &str) {
        let items = match self.items(module) {
            Ok(items) => items,
            Err(error) => {
                self.errors.push(error);
                return;
            }
        };
        for item in &items {
            if !is_public(item) {
                continue;
            }
            match item {
                Item::Mod(m) => match child(module, m) {
                    Ok(next) => {
                        let next = self.in_its_file(next);
                        self.walk(&next, &join(path, &m.ident.to_string()));
                    }
                    Err(error) => self.errors.push(error),
                },
                Item::Use(item) => {
                    let mut leaves = Vec::new();
                    flatten(&item.tree, &mut Vec::new(), &mut leaves);
                    for (segments, name) in leaves {
                        let Some(name) = name else {
                            self.errors.push(format!(
                                "{}: a public glob, `{}::*`; list what it exports",
                                module.file,
                                segments.join("::")
                            ));
                            continue;
                        };
                        match self.follow(module, &segments, 0) {
                            Ok(items) => {
                                for item in items {
                                    self.expose(item, join(path, &name));
                                }
                            }
                            Err(error) => self.errors.push(format!(
                                "{}: `pub use {}`: {error}",
                                module.file,
                                segments.join("::")
                            )),
                        }
                    }
                }
                item => {
                    if let Some(item) = definition(module, item) {
                        let name = item.name.clone();
                        self.expose(item, join(path, &name));
                    }
                }
            }
        }
    }

    fn expose(&mut self, item: Definition, path: String) {
        self.exposed.entry(item).or_default().insert(path);
    }

    /// The public paths of the type `ty` names in `module`; none for a type that
    /// no path reaches.
    fn paths_of(&mut self, module: &Module, ty: &Type) -> Result<Vec<String>, String> {
        let Type::Path(path) = ty else {
            return Err("is no path".to_owned());
        };
        let segments: Vec<_> = path
            .path
            .segments
            .iter()
            .map(|segment| segment.ident.to_string())
            .collect();
        let mut paths = BTreeSet::new();
        for item in self.follow(module, &segments, 0)? {
            if item.alias {
                return Err(format!(
                    "`{}` is an alias; write the impl for the type itself",
                    item.name
                ));
            }
            paths.extend(self.exposed.get(&item).into_iter().flatten().cloned());
        }
        Ok(paths.into_iter().collect())
    }

    /// The definitions a re-exported path names.
    fn follow(
        &mut self,
        from: &Module,
        segments: &[String],
        depth: usize,
    ) -> Result<Vec<Definition>, String> {
        let targets = self.resolve(from, segments, depth)?;
        let mut items = Vec::new();
        let mut module = false;
        for target in targets {
            match target {
                Target::Item(item) => items.push(item),
                // A module of the item's name beside it is private.
                Target::Module(_) => module = true,
            }
        }
        match (items.is_empty(), module) {
            (false, _) => Ok(items),
            (true, true) => Err("is a whole module; re-export its items".to_owned()),
            (true, false) => Err("names nothing the walk finds".to_owned()),
        }
    }

    fn resolve(
        &mut self,
        from: &Module,
        segments: &[String],
        depth: usize,
    ) -> Result<Vec<Target>, String> {
        if depth > 32 {
            return Err("leads in a circle".to_owned());
        }
        let mut here = from.clone();
        let mut rest = segments;
        while let Some((first, tail)) = rest.split_first() {
            match first.as_str() {
                "crate" => here = root(),
                "self" => {}
                "super" => here = self.parent(&here)?,
                _ => break,
            }
            rest = tail;
        }
        let Some((last, modules)) = rest.split_last() else {
            return Ok(vec![Target::Module(here)]);
        };
        for name in modules {
            let next =
                self.lookup(&here, name, depth)?
                    .into_iter()
                    .find_map(|target| match target {
                        Target::Module(module) => Some(module),
                        Target::Item(_) => None,
                    });
            here = next.ok_or_else(|| format!("`{name}` is no module of the library"))?;
        }
        self.lookup(&here, last, depth)
    }

    /// What `name` is in `module`: items and modules in it, or what it imports
    /// under that name.
    fn lookup(&mut self, module: &Module, name: &str, depth: usize) -> Result<Vec<Target>, String> {
        let items = self.items(module)?;
        let mut found = Vec::new();
        let mut imports = Vec::new();
        for item in &items {
            match item {
                Item::Mod(m) if m.ident == name => {
                    let next = child(module, m)?;
                    found.push(Target::Module(self.in_its_file(next)));
                }
                Item::Use(item) => {
                    let mut leaves = Vec::new();
                    flatten(&item.tree, &mut Vec::new(), &mut leaves);
                    imports.extend(leaves);
                }
                item => {
                    if let Some(item) = definition(module, item).filter(|d| d.name == name) {
                        found.push(Target::Item(item));
                    }
                }
            }
        }
        for (segments, bound) in &imports {
            // `use name;` binds a name that is looked up here in turn.
            if bound.as_deref() == Some(name) && segments.as_slice() != [name] {
                found.extend(self.resolve(module, segments, depth + 1)?);
            }
        }
        if found.is_empty() && imports.iter().any(|(_, bound)| bound.is_none()) {
            return Err(format!("`{name}` may come from a glob in {}", module.file));
        }
        Ok(found)
    }

    /// `module`, whose file is the one of the two candidates that exists.
    fn in_its_file(&self, mut module: Module) -> Module {
        if !self.corpus.files.contains_key(&module.file)
            && let Some(stem) = module.file.strip_suffix(".rs")
        {
            let nested = format!("{stem}/mod.rs");
            if self.corpus.files.contains_key(&nested) {
                module.file = nested;
            }
        }
        module
    }

    fn parent(&self, module: &Module) -> Result<Module, String> {
        let mut module = module.clone();
        if module.inline.pop().is_some() {
            return Ok(module);
        }
        let stem = module
            .file
            .strip_suffix("/mod.rs")
            .or_else(|| module.file.strip_suffix(".rs"))
            .unwrap_or(&module.file);
        let Some((dir, _)) = stem.rsplit_once('/') else {
            return Err("has no parent module".to_owned());
        };
        for file in [
            format!("{dir}/lib.rs"),
            format!("{dir}/mod.rs"),
            format!("{dir}.rs"),
        ] {
            if self.corpus.files.contains_key(&file) {
                return Ok(Module {
                    file,
                    inline: Vec::new(),
                });
            }
        }
        Err(format!("{}: no parent module", module.file))
    }
}

fn root() -> Module {
    Module {
        file: ROOT.to_owned(),
        inline: Vec::new(),
    }
}

fn join(path: &str, name: &str) -> String {
    if path.is_empty() {
        name.to_owned()
    } else {
        format!("{path}::{name}")
    }
}

/// The module that `declared` is, inside `module`.
fn child(module: &Module, declared: &syn::ItemMod) -> Result<Module, String> {
    let name = declared.ident.to_string();
    if redirects(&declared.attrs)? {
        return Err(format!("{}: module `{name}` has a `#[path]`", module.file));
    }
    let mut inline = module.inline.clone();
    if declared.content.is_some() {
        inline.push(name);
        return Ok(Module {
            file: module.file.clone(),
            inline,
        });
    }
    if !inline.is_empty() {
        return Err(format!(
            "{}: `{name}` is a file of an inline module",
            module.file
        ));
    }
    let dir = module
        .file
        .strip_suffix("/lib.rs")
        .or_else(|| module.file.strip_suffix("/mod.rs"))
        .or_else(|| module.file.strip_suffix(".rs"))
        .unwrap_or(&module.file);
    Ok(Module {
        file: format!("{dir}/{name}.rs"),
        inline,
    })
}

/// The paths in a use tree, each with the name it binds, or none for a glob.
fn flatten(tree: &UseTree, prefix: &mut Vec<String>, out: &mut Vec<(Vec<String>, Option<String>)>) {
    match tree {
        UseTree::Path(path) => {
            prefix.push(path.ident.to_string());
            flatten(&path.tree, prefix, out);
            prefix.pop();
        }
        UseTree::Group(group) => {
            for tree in &group.items {
                flatten(tree, prefix, out);
            }
        }
        UseTree::Glob(_) => out.push((prefix.clone(), None)),
        UseTree::Name(name) => {
            let mut path = prefix.clone();
            let name = name.ident.to_string();
            if name != "self" {
                path.push(name);
            }
            let bound = path.last().cloned();
            out.push((path, bound));
        }
        UseTree::Rename(rename) => {
            let mut path = prefix.clone();
            let name = rename.ident.to_string();
            if name != "self" {
                path.push(name);
            }
            out.push((path, Some(rename.rename.to_string())));
        }
    }
}

fn attrs(item: &Item) -> &[Attribute] {
    match item {
        Item::Const(i) => &i.attrs,
        Item::Enum(i) => &i.attrs,
        Item::Fn(i) => &i.attrs,
        Item::Mod(i) => &i.attrs,
        Item::Static(i) => &i.attrs,
        Item::Struct(i) => &i.attrs,
        Item::Trait(i) => &i.attrs,
        Item::Type(i) => &i.attrs,
        Item::Union(i) => &i.attrs,
        Item::Use(i) => &i.attrs,
        _ => &[],
    }
}

/// Whether an item is `#[cfg(test)]`, which no consumer builds.
fn is_test(attrs: &[Attribute]) -> bool {
    attrs.iter().any(|attr| {
        attr.path().is_ident("cfg")
            && attr
                .parse_args::<syn::Ident>()
                .is_ok_and(|only| only == "test")
    })
}

/// Whether only a build for tests, unit tests or fault hooks, has an item.
fn is_for_tests(attrs: &[Attribute]) -> bool {
    fn needs_one(only: &syn::Meta) -> bool {
        let inner = |list: &syn::MetaList| {
            list.parse_args_with(
                syn::punctuated::Punctuated::<syn::Meta, syn::Token![,]>::parse_terminated,
            )
            .unwrap_or_default()
        };
        match only {
            syn::Meta::Path(name) => name.is_ident("test") || name.is_ident("pbfhogg_test_hooks"),
            syn::Meta::List(list) if list.path.is_ident("all") => inner(list).iter().any(needs_one),
            syn::Meta::List(list) if list.path.is_ident("any") => {
                let inner = inner(list);
                !inner.is_empty() && inner.iter().all(needs_one)
            }
            _ => false,
        }
    }
    attrs.iter().any(|attr| {
        attr.path().is_ident("cfg")
            && attr
                .parse_args::<syn::Meta>()
                .is_ok_and(|only| needs_one(&only))
    })
}

fn is_public(item: &Item) -> bool {
    let vis = match item {
        Item::Const(i) => &i.vis,
        Item::Enum(i) => &i.vis,
        Item::Fn(i) => &i.vis,
        Item::Mod(i) => &i.vis,
        Item::Static(i) => &i.vis,
        Item::Struct(i) => &i.vis,
        Item::Trait(i) => &i.vis,
        Item::Type(i) => &i.vis,
        Item::Union(i) => &i.vis,
        Item::Use(i) => &i.vis,
        _ => return false,
    };
    matches!(vis, Visibility::Public(_))
}

fn definition(module: &Module, item: &Item) -> Option<Definition> {
    let ident = match item {
        Item::Const(i) => &i.ident,
        Item::Enum(i) => &i.ident,
        Item::Fn(i) => &i.sig.ident,
        Item::Static(i) => &i.ident,
        Item::Struct(i) => &i.ident,
        Item::Trait(i) => &i.ident,
        Item::Type(i) => &i.ident,
        Item::Union(i) => &i.ident,
        _ => return None,
    };
    let takes_host = match item {
        Item::Fn(i) => Some(takes_host(&i.sig)),
        _ => None,
    };
    Some(Definition {
        file: module.file.clone(),
        line: ident.span().start().line,
        name: ident.to_string(),
        takes_host,
        alias: matches!(item, Item::Type(_)),
    })
}

/// Counts the word `Host`.
#[derive(Default)]
struct Hosts(usize);

impl<'ast> Visit<'ast> for Hosts {
    fn visit_ident(&mut self, ident: &'ast syn::Ident) {
        self.0 += usize::from(ident == "Host");
    }
}

/// Whether a parameter is a `&Host`; an error if `Host` stands anywhere else.
fn takes_host(sig: &Signature) -> Result<bool, ()> {
    let taken = sig.inputs.iter().filter(|arg| is_host(arg)).count();
    let mut all = Hosts::default();
    visit::visit_signature(&mut all, sig);
    if all.0 == taken {
        Ok(taken > 0)
    } else {
        Err(())
    }
}

/// Whether an argument is written `name: &Host`, however the path begins.
pub(super) fn is_host(arg: &FnArg) -> bool {
    let FnArg::Typed(arg) = arg else {
        return false;
    };
    let Type::Reference(reference) = &*arg.ty else {
        return false;
    };
    let Type::Path(path) = &*reference.elem else {
        return false;
    };
    reference.mutability.is_none()
        && path.path.segments.last().is_some_and(|last| {
            last.ident == "Host" && matches!(last.arguments, syn::PathArguments::None)
        })
}

/// Whether items, or those of the inline modules among them, give `Host`
/// another name.
fn renames_host(items: &[Item]) -> bool {
    items.iter().any(|item| match item {
        Item::Mod(inner) => inner
            .content
            .as_ref()
            .is_some_and(|(_, items)| renames_host(items)),
        Item::Type(alias) => {
            let mut hosts = Hosts::default();
            hosts.visit_type(&alias.ty);
            hosts.0 > 0
        }
        Item::Use(item) => {
            let mut leaves = Vec::new();
            flatten(&item.tree, &mut Vec::new(), &mut leaves);
            leaves.iter().any(|(path, bound)| {
                path.last().is_some_and(|last| last == "Host")
                    && bound.as_deref().is_some_and(|bound| bound != "Host")
            })
        }
        _ => false,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn corpus(files: &[(&'static str, &'static str)]) -> Corpus {
        Corpus::from_sources(files.iter().copied())
    }

    #[test]
    fn one_path_through_private_modules_and_imports_passes() {
        let tree = corpus(&[
            (
                ROOT,
                "mod read;\nmod commands;\npub mod subset;\npub mod gone;\n\
                 pub(crate) use read::blob;\npub use blob::Blob;\n#[cfg(test)]\npub mod no_file;\n\
                 #[doc(hidden)]\npub use read::blob::hidden as shown;",
            ),
            ("crates/lib/src/read/mod.rs", "pub(crate) mod blob;"),
            (
                "crates/lib/src/read/blob.rs",
                "use std::fmt::*;\npub struct Blob;\npub fn hidden() {}\n#[path = \"x.rs\"]\nmod x;",
            ),
            ("crates/lib/src/commands.rs", "pub(crate) mod extract;"),
            (
                "crates/lib/src/commands/extract.rs",
                "mod run;\npub use self::run::{Region, extract};\nuse super::super::Blob;",
            ),
            (
                "crates/lib/src/commands/extract/run.rs",
                "pub struct Region;\npub fn extract(host: &crate::host::Host) {}",
            ),
            (
                "crates/lib/src/subset.rs",
                "pub use crate::commands::extract::{Region, extract};",
            ),
            (
                "crates/lib/src/gone.rs",
                "#[cfg(unix)]\npub fn trim() {}\n#[cfg(not(unix))]\npub fn trim() {}\n\
                 pub mod inner { pub struct Deep; }",
            ),
        ]);
        assert_eq!(errors(&tree), Vec::<String>::new());
        assert_eq!(
            operations(&tree),
            Ok(BTreeSet::from(["subset::extract".to_owned()]))
        );
    }

    #[test]
    fn a_second_path_and_what_cannot_be_followed_are_refused() {
        let blob = ("crates/lib/src/blob.rs", "pub struct Blob;");
        for (root, needle) in [
            ("pub mod blob;\npub use blob::Blob;", "2 public paths"),
            (
                "mod blob;\npub use blob::Blob;\n#[doc(hidden)]\npub use blob::Blob as Old;",
                "Blob, Old",
            ),
            ("mod blob;\npub use blob::*;", "a public glob"),
            ("mod blob;\npub use blob;", "a whole module"),
            ("mod blob;\npub use blob::{self};", "a whole module"),
            ("mod blob;\npub use blob::Other;", "names nothing"),
            ("pub use bytes::Bytes;", "`bytes` is no module"),
            ("#[path = \"blob.rs\"]\npub mod b;", "has a `#[path]`"),
            ("pub mod missing;", "missing.rs is missing"),
        ] {
            let found = errors(&corpus(&[(ROOT, root), blob]));
            assert_eq!(found.len(), 1, "{root}: {found:?}");
            assert!(found[0].contains(needle), "{root}: {found:?}");
        }
    }

    #[test]
    fn a_name_from_a_glob_is_refused_only_where_a_public_path_needs_it() {
        let files = |last| {
            corpus(&[
                (ROOT, "mod a;\nmod b;\npub use a::Thing;"),
                ("crates/lib/src/a.rs", last),
                ("crates/lib/src/b.rs", "pub struct Thing;"),
            ])
        };
        let through = errors(&files("pub use crate::b::*;"));
        assert_eq!(through.len(), 1, "{through:?}");
        assert!(through[0].contains("may come from a glob"), "{through:?}");
        let beside = errors(&files("use crate::b::*;\npub struct Thing;"));
        assert_eq!(beside, Vec::<String>::new());
    }

    #[test]
    fn an_operation_is_a_function_that_takes_a_host() {
        let one = |text| operations(&corpus(&[(ROOT, text)]));
        assert_eq!(
            one(
                "pub fn run(input: &Path, host: &crate::host::Host) {}\npub fn parse(s: &str) {}\n\
                 fn private(host: Host) {}\npub struct Host;"
            ),
            Ok(BTreeSet::from(["run".to_owned()]))
        );
        for (text, needle) in [
            ("pub fn run(host: Host) {}", "mentions `Host`"),
            ("pub fn run(host: &mut Host) {}", "mentions `Host`"),
            ("pub fn run(host: Arc<Host>) {}", "mentions `Host`"),
            ("pub fn run(f: impl Fn(&Host)) {}", "mentions `Host`"),
            (
                "pub fn run<H>(host: H) where H: Borrow<crate::host::Host> {}",
                "mentions `Host`",
            ),
            (
                "use crate::host::Host as RunHost;\npub fn run(host: &RunHost) {}",
                "another name",
            ),
            (
                "type Run = Arc<Host>;\npub fn run(host: Run) {}",
                "another name",
            ),
            (
                "#[cfg(unix)]\npub fn run(host: &Host) {}\n#[cfg(not(unix))]\npub fn run() {}",
                "in some builds",
            ),
        ] {
            let found = one(text).expect_err(text);
            assert_eq!(found.len(), 1, "{text}: {found:?}");
            assert!(found[0].contains(needle), "{text}: {found:?}");
        }
    }

    #[test]
    fn another_name_for_the_host_is_refused_in_any_file() {
        for text in [
            "pub(crate) use crate::host::Host as RunHost;",
            "mod inner { pub(super) type Run<'a> = &'a crate::host::Host; }",
        ] {
            let tree = corpus(&[(ROOT, "mod other;"), ("crates/lib/src/other.rs", text)]);
            let found = operations(&tree).expect_err(text);
            assert_eq!(
                found,
                ["crates/lib/src/other.rs: gives `Host` another name"]
            );
        }
    }

    #[test]
    fn a_method_that_takes_a_host_is_found_wherever_its_impl_is() {
        let tree = |impls| {
            corpus(&[
                (
                    ROOT,
                    "pub mod host;\nmod read;\npub use read::Reader;\npub mod scratch;",
                ),
                (
                    "crates/lib/src/host.rs",
                    "pub struct Host;\nimpl Host { pub fn like(other: &Host) -> Host { Host } }",
                ),
                (
                    "crates/lib/src/read.rs",
                    "pub struct Reader<R>(R);\npub struct Hidden;",
                ),
                (
                    "crates/lib/src/scratch.rs",
                    "pub struct Run;\nimpl Run { pub fn create(host: &Host) -> Self { Run } }",
                ),
                ("crates/lib/src/impls.rs", impls),
            ])
        };
        let paths = |names: &[&str]| Ok(names.iter().map(|name| (*name).to_owned()).collect());
        for (impls, expected) in [
            ("", &["scratch::Run::create"][..]),
            (
                "use crate::read::Reader;\nimpl Reader<File> { pub fn open(p: &Path, h: &Host) {} \
                 pub fn new() {} fn own(h: &Host) {} pub(crate) fn inner(h: Host) {} }",
                &["Reader::open", "scratch::Run::create"],
            ),
            (
                "mod deep { impl<R> super::super::read::Reader<R> { pub fn open(h: &Host) {} } }",
                &["Reader::open", "scratch::Run::create"],
            ),
            (
                "impl crate::read::Hidden { pub fn open(h: &Host) {} }",
                &["scratch::Run::create"],
            ),
            (
                "impl crate::Reader<u8> { #[cfg(pbfhogg_test_hooks)] pub fn a(h: &Host) {} \
                 #[cfg(all(unix, any(test, pbfhogg_test_hooks)))] pub fn b(h: &Host) {} }\n\
                 #[cfg(test)] mod tests { impl Mock { pub fn c(h: &Host) {} } }\n\
                 impl Clone for crate::Reader<u8> { fn d(h: &Host) {} }",
                &["scratch::Run::create"],
            ),
            (
                "impl crate::Reader<u8> { #[cfg(any(unix, pbfhogg_test_hooks))] \
                 pub fn a(h: &Host) {} }",
                &["Reader::a", "scratch::Run::create"],
            ),
        ] {
            assert_eq!(methods(&tree(impls)), paths(expected), "{impls}");
        }
        for (impls, needle) in [
            ("impl Nowhere { pub fn open(h: &Host) {} }", "names nothing"),
            (
                "type FileReader = crate::Reader<File>;\n\
                 impl FileReader { pub fn open(h: &Host) {} }",
                "is an alias",
            ),
            (
                "impl crate::Reader<u8> { pub fn open(h: Host) {} }",
                "mentions `Host`",
            ),
        ] {
            let found = methods(&tree(impls)).expect_err(impls);
            assert_eq!(found.len(), 1, "{impls}: {found:?}");
            assert!(found[0].contains(needle), "{impls}: {found:?}");
        }
    }
}
