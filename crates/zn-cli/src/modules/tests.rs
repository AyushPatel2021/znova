use super::*;
use crate::tests::{Scratch, manifest, write_module};

fn names(modules: &[Module]) -> Vec<&str> {
    modules.iter().map(Module::name).collect()
}

#[test]
fn depends_come_from_the_parent_folder_then_the_module_path() -> Result<(), CliError> {
    let s = Scratch::new("deps");
    let work = s.path().join("work");
    let shared = s.path().join("shared");
    let app = write_module(&work, "app", &manifest("app", &["mid", "core"]), None);
    write_module(&work, "mid", &manifest("mid", &["core"]), None);
    write_module(&shared, "core", &manifest("core", &[]), None);
    // A copy of `mid` further down the path never wins over the parent folder's.
    write_module(&shared, "mid", &manifest("mid", &["missing"]), None);
    let found = with_depends(vec![load(&app)?], std::slice::from_ref(&shared))?;
    assert_eq!(names(&found), ["core", "mid", "app"]);
    assert_eq!(found[1].dir, work.join("mid"));
    Ok(())
}

#[test]
fn a_missing_dependency_names_who_needs_it_and_where_it_looked() -> Result<(), CliError> {
    let s = Scratch::new("missing");
    let app = write_module(s.path(), "app", &manifest("app", &["core"]), None);
    // A folder named like the dependency that holds another module does not count.
    write_module(s.path(), "core", &manifest("other", &[]), None);
    let e = with_depends(vec![load(&app)?], &[])
        .err()
        .map(|e| e.to_string());
    let e = e.unwrap_or_default();
    assert!(e.starts_with("ZN-C703: app depends on core"), "{e}");
    assert!(e.contains(&s.path().display().to_string()), "{e}");
    Ok(())
}

#[test]
fn cycles_and_repeated_roots_are_refused() -> Result<(), CliError> {
    let s = Scratch::new("cycle");
    let a = write_module(s.path(), "a", &manifest("a", &["b"]), None);
    write_module(s.path(), "b", &manifest("b", &["a"]), None);
    let e = with_depends(vec![load(&a)?], &[])
        .err()
        .map(|e| e.to_string());
    assert_eq!(
        e.as_deref(),
        Some("ZN-C703: these modules depend on each other in a cycle: a, b")
    );
    let other = Scratch::new("cycle2");
    let a2 = write_module(other.path(), "a", &manifest("a", &[]), None);
    let e = with_depends(vec![load(&a2)?, load(&a2)?], &[])
        .err()
        .map(|e| e.code());
    assert_eq!(e, Some("ZN-C702"));
    Ok(())
}

#[test]
fn load_refuses_what_is_not_a_built_module() {
    let s = Scratch::new("load");
    let empty = s.path().join("empty");
    let unbuilt = s.path().join("unbuilt");
    for dir in [&empty, &unbuilt] {
        if let Err(e) = std::fs::create_dir_all(dir) {
            panic!("{e}");
        }
    }
    if let Err(e) = std::fs::write(unbuilt.join("module.ts"), "") {
        panic!("{e}");
    }
    let code = |dir: &Path| load(dir).err().map(|e| (e.code(), e.to_string()));
    let missing = code(&s.path().join("nothing"));
    assert!(matches!(missing, Some(("ZN-C702", ref m)) if m.contains("is not a folder")));
    let empty = code(&empty);
    assert!(matches!(empty, Some(("ZN-C702", ref m)) if m.contains("holds no module")));
    let unbuilt = code(&unbuilt);
    assert!(matches!(unbuilt, Some(("ZN-M076", ref m)) if m.contains("build the module first")));
}
