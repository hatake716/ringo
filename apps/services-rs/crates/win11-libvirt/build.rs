fn main() {
    println!("cargo:rustc-link-lib=virt");
    println!("cargo:rustc-link-lib=virt-qemu");
}
