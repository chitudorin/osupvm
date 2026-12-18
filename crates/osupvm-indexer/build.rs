fn main() {
    println!("cargo:rerun-if-changed=cpp/xdc1_bridge.cpp");
    println!("cargo:rerun-if-changed=cpp/xdc1.cpp");

    cc::Build::new()
        .cpp(true)
        .std("c++17")
        .opt_level(2)
        .file("cpp/xdc1_bridge.cpp")
        .include("cpp")
        .warnings(false)
        .compile("osupvm_xdc1");
}
