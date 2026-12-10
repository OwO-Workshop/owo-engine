//! Static web-only dual-WASM `dist/` bundler CLI invoked by `scripts/build-sxs-web-dist.sh`.

#[cfg(target_arch = "wasm32")]
fn main() {}

#[cfg(not(target_arch = "wasm32"))]
fn main() {
    let args: Vec<String> = std::env::args().collect();
    if args.len() != 4 {
        eprintln!("Usage: sxs_web_dist <out_dir> <webgpu_wasm_path> <webgl_wasm_path>");
        std::process::exit(2);
    }

    let out_dir = std::path::Path::new(&args[1]);
    let webgpu_bytes = std::fs::read(&args[2]).unwrap_or_else(|e| {
        eprintln!("sxs_web_dist: failed to read webgpu wasm {}: {e}", args[2]);
        std::process::exit(1);
    });
    let webgl_bytes = std::fs::read(&args[3]).unwrap_or_else(|e| {
        eprintln!("sxs_web_dist: failed to read webgl wasm {}: {e}", args[3]);
        std::process::exit(1);
    });

    match sxs_presentation::assemble_static_web_dist(out_dir, &webgpu_bytes, &webgl_bytes) {
        Ok(manifest) => {
            println!("{}", manifest.to_json());
        }
        Err(err) => {
            eprintln!("sxs_web_dist: error: {err}");
            std::process::exit(1);
        }
    }
}
