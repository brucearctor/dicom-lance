#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    dicom_lance::cli::run().await
}
