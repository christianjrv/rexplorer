//! Pone el icono al ejecutable. gpui lo usa tambien para la ventana.

fn main() {
    println!("cargo::rerun-if-changed=assets/icono.rc");
    println!("cargo::rerun-if-changed=assets/icono.ico");
    embed_resource::compile("assets/icono.rc", embed_resource::NONE)
        .manifest_required()
        .unwrap();
}
