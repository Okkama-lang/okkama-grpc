//! Generates the Echo service from the pinned tests/proto/echo.proto with
//! protox (a protobuf compiler in Rust), so no protoc is needed.
fn main() -> Result<(), Box<dyn std::error::Error>> {
    let proto = "../tests/proto/echo.proto";
    println!("cargo:rerun-if-changed={proto}");
    let descriptors = protox::compile([proto], ["../tests/proto"])?;
    tonic_prost_build::configure().build_client(false).build_server(true).compile_fds(descriptors)?;
    Ok(())
}
