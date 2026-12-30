fn main() -> Result<(), Box<dyn std::error::Error>> {
    sophia_system::provider::run(sophia_system::Sampler::default())
}
