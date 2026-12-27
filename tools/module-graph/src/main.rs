//! Parse Rust without building the target. Emit source facts, never inferred edges.
use proc_macro2::Span;
use quote::ToTokens;
use serde_json::{Value, json};
use std::{
    env, fs,
    io::{self, Write},
    path::Path,
};
use syn::{
    Attribute, Item, UseTree,
    spanned::Spanned,
    visit::{self, Visit},
};

#[derive(Default)]
struct Facts {
    scope: Vec<String>,
    guards: Vec<String>,
    items: Vec<Value>,
    block_depth: usize,
}

impl Facts {
    fn record(&mut self, kind: &str, path: &str, span: Span, hint: Option<&str>) {
        self.items.push(json!({
            "scope": self.scope, "guards": self.guards, "kind": kind,
            "path": path, "line": span.start().line, "hint": hint
        }));
    }

    fn attrs(&mut self, attrs: &[Attribute]) {
        for attr in attrs {
            self.visit_attribute(attr);
        }
    }

    fn imports(&mut self, kind: &str, prefix: &mut Vec<String>, tree: &UseTree) {
        match tree {
            UseTree::Path(part) => {
                prefix.push(part.ident.to_string());
                self.imports(kind, prefix, &part.tree);
                prefix.pop();
            }
            UseTree::Group(group) => {
                for node in &group.items {
                    self.imports(kind, prefix, node);
                }
            }
            _ => {
                let (leaf, alias) = match tree {
                    UseTree::Name(name) => (name.ident.to_string(), None),
                    UseTree::Rename(pair) => {
                        (pair.ident.to_string(), Some(pair.rename.to_string()))
                    }
                    UseTree::Glob(_) => ("*".into(), None),
                    _ => unreachable!(),
                };
                let mut path = prefix.clone();
                if leaf != "self" || path.is_empty() {
                    path.push(leaf);
                }
                self.record(kind, &path.join("::"), tree.span(), alias.as_deref());
            }
        }
    }
}

// syn visits an item's outer attributes first. Scope the guard stack at the
// nodes that can introduce conditionally compiled statements or fields.
macro_rules! guarded {
    ($($method:ident: $ty:ident),* $(,)?) => {$(
        fn $method(&mut self, node: &'ast syn::$ty) {
            let mark = self.guards.len();
            visit::$method(self, node);
            self.guards.truncate(mark);
        }
    )*};
}

impl<'ast> Visit<'ast> for Facts {
    guarded! {
        visit_expr: Expr, visit_local: Local, visit_stmt_macro: StmtMacro,
        visit_impl_item: ImplItem, visit_trait_item: TraitItem, visit_arm: Arm,
        visit_field: Field, visit_field_value: FieldValue, visit_variant: Variant,
        visit_foreign_item: ForeignItem, visit_fn_arg: FnArg, visit_pat: Pat,
    }

    fn visit_attribute(&mut self, attr: &'ast Attribute) {
        let path = attr.path();
        if path.is_ident("cfg") || path.is_ident("cfg_attr") {
            self.guards.push(attr.meta.to_token_stream().to_string());
        } else if path
            .segments
            .last()
            .is_some_and(|s| s.ident == "test" || s.ident == "bench")
        {
            self.guards.push("test".to_owned());
        }
    }

    fn visit_block(&mut self, block: &'ast syn::Block) {
        self.block_depth += 1;
        visit::visit_block(self, block);
        self.block_depth -= 1;
    }

    fn visit_item(&mut self, item: &'ast Item) {
        let mark = self.guards.len();
        if self.block_depth == 0 {
            let declaration = match item {
                Item::Struct(i) => Some((&i.ident, &i.attrs)),
                Item::Enum(i) => Some((&i.ident, &i.attrs)),
                Item::Fn(i) => Some((&i.sig.ident, &i.attrs)),
                Item::Const(i) => Some((&i.ident, &i.attrs)),
                Item::Static(i) => Some((&i.ident, &i.attrs)),
                Item::Trait(i) => Some((&i.ident, &i.attrs)),
                Item::Type(i) => Some((&i.ident, &i.attrs)),
                Item::Union(i) => Some((&i.ident, &i.attrs)),
                _ => None,
            };
            if let Some((name, attrs)) = declaration {
                self.attrs(attrs);
                let kind = if matches!(
                    item,
                    Item::Struct(_)
                        | Item::Enum(_)
                        | Item::Type(_)
                        | Item::Trait(_)
                        | Item::Union(_)
                ) {
                    "type"
                } else {
                    "declaration"
                };
                self.record(kind, &name.to_string(), name.span(), None);
                self.guards.truncate(mark);
            }
        }
        visit::visit_item(self, item);
        self.guards.truncate(mark);
    }

    fn visit_item_mod(&mut self, module: &'ast syn::ItemMod) {
        self.attrs(&module.attrs);
        let name = module.ident.to_string().trim_start_matches("r#").to_owned();
        if let Some((_, items)) = &module.content {
            self.record("inline", &name, module.ident.span(), None);
            self.scope.push(name);
            for item in items {
                self.visit_item(item);
            }
            self.scope.pop();
        } else {
            let hint = module.attrs.iter().find_map(|attr| {
                if attr.path().is_ident("path")
                    && let syn::Meta::NameValue(value) = &attr.meta
                    && let syn::Expr::Lit(literal) = &value.value
                    && let syn::Lit::Str(path) = &literal.lit
                {
                    Some(path.value())
                } else {
                    None
                }
            });
            self.record("module", &name, module.ident.span(), hint.as_deref());
        }
    }

    fn visit_item_use(&mut self, item: &'ast syn::ItemUse) {
        self.attrs(&item.attrs);
        let kind = if matches!(item.vis, syn::Visibility::Inherited) {
            "use"
        } else {
            "reexport"
        };
        self.imports(kind, &mut vec![], &item.tree);
    }

    fn visit_path(&mut self, path: &'ast syn::Path) {
        if path.segments.len() >= 2 {
            let parts: Vec<_> = path.segments.iter().map(|s| s.ident.to_string()).collect();
            self.record("path", &parts.join("::"), path.span(), None);
        }
        visit::visit_path(self, path);
    }

    fn visit_macro(&mut self, mac: &'ast syn::Macro) {
        self.record(
            "macro",
            &mac.path.to_token_stream().to_string(),
            mac.span(),
            None,
        );
    }
}

fn scan(dir: &Path, root: &Path, output: &mut impl Write) -> io::Result<()> {
    let mut files = fs::read_dir(dir)?.collect::<Result<Vec<_>, _>>()?;
    files.sort_by_key(|entry| entry.file_name());
    for entry in files {
        let path = entry.path();
        let kind = entry.file_type()?;
        if kind.is_dir() {
            scan(&path, root, output)?;
        } else if kind.is_file() && path.extension().is_some_and(|ext| ext == "rs") {
            let relative = path
                .strip_prefix(root)
                .unwrap()
                .to_string_lossy()
                .replace('\\', "/");
            let file = syn::parse_file(&fs::read_to_string(&path)?).map_err(|error| {
                io::Error::new(io::ErrorKind::InvalidData, format!("{relative}: {error}"))
            })?;
            let mut facts = Facts::default();
            facts.visit_file(&file);
            let record = json!({"file": format!("src/{relative}"), "guards": facts.guards, "items": facts.items});
            serde_json::to_writer(&mut *output, &record)?;
            writeln!(output)?;
        }
    }
    Ok(())
}

fn main() -> io::Result<()> {
    let dir = env::args_os().nth(1).expect("pass a src directory");
    let mut output = io::BufWriter::new(io::stdout().lock());
    scan(Path::new(&dir), Path::new(&dir), &mut output)?;
    output.flush()
}
