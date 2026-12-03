//! Run the add-in helper on its own, to test it against a real webview
//! without launching the app:
//!
//!     cargo run --example helper_probe
//!
//! Listens on 127.0.0.1 until interrupted. See src/helper.rs.

fn main() {
    println!("add-in helper listening on 127.0.0.1:{}", pptx_font_manager_lib::HELPER_PORT);
    if let Err(e) = pptx_font_manager_lib::probe_helper_serve() {
        eprintln!("could not listen: {e}");
        std::process::exit(1);
    }
}
