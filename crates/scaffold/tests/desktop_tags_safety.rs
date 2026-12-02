use pinkbin_scaffold::{compile_all, detect_compiled, detect_for, load_dir};
use std::{fs, path::Path};

#[test]
fn desktop_directory_tags_require_the_name_and_both_markers() {
    let manifests = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../scaffolds");
    let scaffolds = load_dir(&manifests).unwrap();
    let compiled = compile_all(&scaffolds);
    let check = |path: &Path, expected: Option<&str>| {
        assert_eq!(
            detect_for(&scaffolds, path).as_deref(),
            expected,
            "{path:?}"
        );
        assert_eq!(
            detect_compiled(&compiled, path).as_deref(),
            expected,
            "{path:?}"
        );
    };
    let tmp = Path::new(env!("CARGO_TARGET_TMPDIR"))
        .join(format!("pinkbin-directory-tags-{}", std::process::id()));
    fs::create_dir(&tmp).unwrap();
    for (id, folder, markers) in [
        (
            "vscode",
            "Microsoft VS Code",
            ["Code.exe", "resources/app/product.json"],
        ),
        (
            "steam",
            "Steam",
            ["steam.exe", "steamapps/libraryfolders.vdf"],
        ),
        (
            "rust-cargo",
            ".cargo",
            ["bin/cargo.exe", "registry/CACHEDIR.TAG"],
        ),
    ] {
        let scaffold = scaffolds.iter().find(|s| s.id == id).unwrap();
        assert!(scaffold.scopes.is_empty(), "{id} is a directory tag");
        let root = tmp.join(folder);
        fs::create_dir(&root).unwrap();
        check(&root, None);
        for marker in markers {
            let file = root.join(marker);
            fs::create_dir_all(file.parent().unwrap()).unwrap();
            fs::write(&file, b"fixture").unwrap();
            check(&root, None);
            fs::remove_file(file).unwrap();
        }
        for marker in markers {
            fs::write(root.join(marker), b"fixture").unwrap();
        }
        check(&root, Some(id));
        let unrelated = tmp.join("unrelated-project");
        fs::rename(&root, &unrelated).unwrap();
        check(&unrelated, None);
        fs::remove_dir_all(unrelated).unwrap();
    }
    fs::remove_dir(tmp).unwrap();
}
