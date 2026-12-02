use pinkbin_scaffold::Scaffold;

fn main() -> anyhow::Result<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.is_empty() {
        eprintln!("usage: pinkbin-scaffold-lint <file.toml> [...]");
        std::process::exit(2);
    }

    let mut errors = 0usize;
    for path in args {
        let text = std::fs::read_to_string(&path)?;
        // Tag-only manifests declare an explicit empty scope list. Keep warning on omissions.
        match toml::from_str::<toml::Table>(&text).and_then(|table| {
            let declared = table.contains_key("scope") || table.contains_key("scopes");
            table.try_into::<Scaffold>().map(|s| (s, declared))
        }) {
            Ok((s, declared)) => {
                if s.scopes.is_empty() && !declared {
                    eprintln!("WARN: {} has no scopes", path);
                }
                println!("ok: {} ({})", path, s.id);
            }
            Err(e) => {
                eprintln!("FAIL: {}: {}", path, e);
                errors += 1;
            }
        }
    }
    if errors > 0 {
        std::process::exit(1);
    }
    Ok(())
}
