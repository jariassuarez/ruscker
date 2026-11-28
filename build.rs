fn main() -> Result<(), Box<dyn std::error::Error>> {
    let protos = [
        "proto/ruscker/v1/node.proto",
        "proto/ruscker/v1/image.proto",
        "proto/ruscker/v1/network.proto",
        "proto/ruscker/v1/link.proto",
        "proto/ruscker/v1/volume.proto",
    ];
    for p in &protos {
        println!("cargo:rerun-if-changed={p}");
    }

    tonic_build::configure()
        .build_server(true)
        .build_client(true)
        .compile_protos(&protos, &["proto"])?;

    Ok(())
}
