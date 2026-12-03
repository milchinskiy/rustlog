fn main() -> Result<(), Box<dyn std::error::Error>> {
    rustlog::init()?;
    rustlog::info!(target: "network", status = 200, elapsed_ms = 42, "Request completed");
    {
        rustlog::scope_time!(target: "worker", "startup");
        rustlog::debug!("Starting workers");
    }
    rustlog::global().unwrap().flush()?;
    Ok(())
}
