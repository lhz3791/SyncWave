fn main() {
    #[cfg(windows)]
    {
        println!("cargo:rerun-if-changed=icons/icon.ico");
        println!("cargo:rerun-if-changed=windows.rc");
        println!("cargo:rerun-if-changed=windows.manifest");
        embed_resource::compile("windows.rc", embed_resource::NONE)
            .manifest_required()
            .expect("编译应用图标和 Windows 清单失败");
    }
}
