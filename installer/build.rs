use std::env;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::process::Command;

fn main() {
    println!("cargo:rerun-if-changed=assets/nihility.ico");
    println!("cargo:rerun-if-changed=build.rs");

    if env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        return;
    }

    compile_windows_icon();
}

fn compile_windows_icon() {
    let manifest_dir = env::var("CARGO_MANIFEST_DIR").expect("CARGO_MANIFEST_DIR is not set");
    let ico_path = Path::new(&manifest_dir).join("assets").join("nihility.ico");
    if !ico_path.is_file() {
        panic!("Missing Windows icon asset at {}", ico_path.display());
    }

    let ico_str = ico_path
        .to_str()
        .unwrap_or_else(|| panic!("Non-UTF8 icon path: {}", ico_path.display()));
    let normalized = ico_str.strip_prefix(r"\\?\").unwrap_or(ico_str);
    let escaped_path = normalized.replace('\\', "/").replace('"', "\\\"");

    let out_dir = PathBuf::from(env::var("OUT_DIR").expect("OUT_DIR is not set"));
    let rc_path = out_dir.join("nihility_icon.rc");
    let rc_contents = format!("1 ICON \"{escaped_path}\"\n");
    fs::write(&rc_path, rc_contents).unwrap_or_else(|err| {
        panic!("Failed to write {}: {err}", rc_path.display());
    });

    match env::var("CARGO_CFG_TARGET_ENV").as_deref() {
        Ok("msvc") => compile_msvc_rc(&out_dir, &rc_path),
        Ok("gnu") => compile_gnu_windres(&out_dir, &rc_path),
        other => panic!("Unsupported Windows CARGO_CFG_TARGET_ENV: {other:?}"),
    }
}

fn compile_msvc_rc(out_dir: &Path, rc_path: &Path) {
    let res_path = out_dir.join("nihility_icon.res");
    let rc_exe = find_rc_exe();
    let status = Command::new(&rc_exe)
        .arg("/nologo")
        .arg("/fo")
        .arg(&res_path)
        .arg(rc_path)
        .status()
        .unwrap_or_else(|err| {
            panic!(
                "Failed to execute Windows resource compiler {}: {err}",
                rc_exe.display()
            );
        });
    if !status.success() {
        panic!(
            "Windows resource compiler {} exited with {status} for {}",
            rc_exe.display(),
            rc_path.display()
        );
    }
    if !res_path.is_file() {
        panic!(
            "Windows resource compiler {} did not produce {}",
            rc_exe.display(),
            res_path.display()
        );
    }
    println!("cargo:rustc-link-arg-bins={}", res_path.display());
}

fn find_rc_exe() -> PathBuf {
    if let Some(path_var) = env::var_os("PATH") {
        for dir in env::split_paths(&path_var) {
            let candidate = dir.join("rc.exe");
            if candidate.is_file() {
                return candidate;
            }
        }
    }

    let kits_roots = [
        env::var_os("ProgramFiles(x86)").map(PathBuf::from),
        Some(PathBuf::from(r"C:\Program Files (x86)")),
    ];

    let mut best: Option<(Vec<u64>, String, PathBuf)> = None;
    for root in kits_roots.into_iter().flatten() {
        let bin_dir = root.join("Windows Kits").join("10").join("bin");
        let Ok(entries) = fs::read_dir(&bin_dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            let candidate = entry.path().join("x64").join("rc.exe");
            if !candidate.is_file() {
                continue;
            }
            let version_key: Vec<u64> = name
                .split('.')
                .map(|part| part.parse::<u64>().unwrap_or(0))
                .collect();
            let replace = match &best {
                None => true,
                Some((best_ver, best_name, _)) => (&version_key, &name) > (best_ver, best_name),
            };
            if replace {
                best = Some((version_key, name, candidate));
            }
        }
    }

    best.map(|(_, _, path)| path).unwrap_or_else(|| {
        panic!("Unable to locate rc.exe in PATH or Windows Kits 10 SDK bin directory")
    })
}

fn compile_gnu_windres(out_dir: &Path, rc_path: &Path) {
    let obj_path = out_dir.join("nihility_icon.o");
    let candidates = ["x86_64-w64-mingw32-windres", "windres"];
    for tool in candidates {
        match Command::new(tool)
            .arg("--input")
            .arg(rc_path)
            .arg("--output")
            .arg(&obj_path)
            .arg("--output-format=coff")
            .status()
        {
            Ok(status) => {
                if !status.success() {
                    panic!(
                        "Resource compiler {tool} exited with {status} for {}",
                        rc_path.display()
                    );
                }
                if !obj_path.is_file() {
                    panic!(
                        "Resource compiler {tool} did not produce {}",
                        obj_path.display()
                    );
                }
                println!("cargo:rustc-link-arg-bins={}", obj_path.display());
                return;
            }
            Err(err) if err.kind() == io::ErrorKind::NotFound => continue,
            Err(err) => {
                panic!("Failed to execute resource compiler {tool}: {err}");
            }
        }
    }

    panic!(
        "Unable to locate MinGW resource compiler (tried x86_64-w64-mingw32-windres and windres)"
    );
}
