use std::env;
use std::path::PathBuf;
use std::process::Command;

fn run(command: &mut Command) {
    let status = command
        .status()
        .unwrap_or_else(|error| panic!("failed to start {command:?}: {error}"));
    assert!(status.success(), "{command:?} failed: {status}");
}

fn main() {
    println!("cargo::rerun-if-changed=build.rs");
    println!("cargo::rerun-if-changed=src/hevc.m");

    println!("cargo::rerun-if-env-changed=MACOSX_DEPLOYMENT_TARGET");
    if env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("macos") {
        return;
    }
    let (arch, minimum) = match env::var("CARGO_CFG_TARGET_ARCH").as_deref() {
        Ok("aarch64") => ("arm64", "11.0"),
        Ok("x86_64") => ("x86_64", "10.13"),
        other => panic!("unsupported macOS architecture: {other:?}"),
    };
    let minimum = env::var("MACOSX_DEPLOYMENT_TARGET").unwrap_or_else(|_| minimum.into());
    let out = PathBuf::from(env::var_os("OUT_DIR").expect("cargo sets OUT_DIR"));
    let objects = [
        out.join("metal.o"),
        out.join("hardware.o"),
        out.join("hevc.o"),
    ];
    let library = out.join("libffmetal.a");

    for (src, object) in ["src/metal.m", "src/hardware.m", "src/hevc.m"]
        .into_iter()
        .zip(&objects)
    {
        println!("cargo::rerun-if-changed={src}");
        run(Command::new("xcrun")
            .args([
                "--sdk",
                "macosx",
                "clang",
                "-fobjc-arc",
                "-fblocks",
                "-O2",
                "-Wall",
            ])
            .args(["-arch", arch])
            .arg(format!("-mmacosx-version-min={minimum}"))
            .args(["-c", src, "-o"])
            .arg(object));
    }
    run(Command::new("xcrun")
        .args(["--sdk", "macosx", "ar", "rcs"])
        .arg(&library)
        .args(objects));

    println!("cargo::rustc-link-search=native={}", out.display());
    println!("cargo::rustc-link-lib=static=ffmetal");
    // CoreGraphics is required for MTLCreateSystemDefaultDevice to work in a CLI process.
    for framework in [
        "Foundation",
        "Metal",
        "CoreGraphics",
        "CoreImage",
        "AVFoundation",
        "VideoToolbox",
        "CoreMedia",
        "CoreVideo",
        "AudioToolbox",
    ] {
        println!("cargo::rustc-link-lib=framework={framework}");
    }
    println!("cargo::rustc-link-lib=dylib=objc");
}
