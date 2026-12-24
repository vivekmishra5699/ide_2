//! ES modules for extension code (`"type": "module"` packages, `.mjs`
//! files, `import()` from CommonJS): QuickJS runs them natively; where a
//! module comes from is decided in JavaScript (`loader.js`: `esmResolve`,
//! `esmSource`), so Node's resolution, the per-extension `vscode` module and
//! the completed built-ins are shared with `require`.
//!
//! Only names that belong to extension code are handled here: a base that
//! is a file path (or one of the host's own module names) or an absolute
//! specifier. Everything else falls through to LLRT's loader for its
//! built-in modules.

use rquickjs::loader::{Loader, Resolver};
use rquickjs::module::Declared;
use rquickjs::{Ctx, Error, Function, Module, Object, Result};

/// Module names the host makes up: built-ins, `vscode` per extension, and
/// CommonJS files imported from a module.
const OWN: &[&str] = &["ide2-builtin:", "ide2-vscode:", "ide2-cjs:", "ide2-json:"];

fn ours(name: &str) -> bool {
    name.starts_with('/') || OWN.iter().any(|p| name.starts_with(p))
}

fn host_fn<'js>(ctx: &Ctx<'js>, name: &str) -> Result<Function<'js>> {
    ctx.globals().get::<_, Object>("__host")?.get(name)
}

pub struct EsmResolver;

impl Resolver for EsmResolver {
    fn resolve<'js>(&mut self, ctx: &Ctx<'js>, base: &str, name: &str) -> Result<String> {
        if !(ours(base) || name.starts_with('/') || name.starts_with("file:")) {
            return Err(Error::new_resolving(base, name));
        }
        let Ok(f) = host_fn(ctx, "esmResolve") else { return Err(Error::new_resolving(base, name)) };
        f.call((base, name))
    }
}

pub struct EsmLoader;

impl Loader for EsmLoader {
    fn load<'js>(&mut self, ctx: &Ctx<'js>, name: &str) -> Result<Module<'js, Declared>> {
        if !ours(name) {
            return Err(Error::new_loading(name));
        }
        let Ok(f) = host_fn(ctx, "esmSource") else { return Err(Error::new_loading(name)) };
        let source: String = f.call((name,))?;
        let module = Module::declare(ctx.clone(), name, source)?;
        if name.starts_with('/') {
            // `import.meta.url` / `dirname` / `filename`, as Node sets them.
            let meta = module.meta()?;
            let url: String = host_fn(ctx, "fileUrlOf")?.call((name,))?;
            meta.set("url", url)?;
            meta.set("filename", name)?;
            meta.set("dirname", std::path::Path::new(name).parent().map(|p| p.to_string_lossy().into_owned()).unwrap_or_default())?;
            // `import.meta.resolve(specifier)` for this module.
            let resolve: Function = host_fn(ctx, "esmMetaResolve")?.call((name,))?;
            meta.set("resolve", resolve)?;
        }
        Ok(module)
    }
}
