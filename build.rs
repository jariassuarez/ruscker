fn main() -> Result<(), Box<dyn std::error::Error>> {
    println!("cargo:rerun-if-changed=proto/ruscker/v1/node.proto");
    println!("cargo:rerun-if-changed=proto/ruscker/v1/image.proto");

    tonic_build::configure()
        .build_server(true)
        .build_client(true)
        .compile_protos(
            &[
                "proto/ruscker/v1/node.proto",
                "proto/ruscker/v1/image.proto",
            ],
            &["proto"],
        )?;

    Ok(())
}
