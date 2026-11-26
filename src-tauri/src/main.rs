fn main() {
    if std::env::args_os()
        .nth(1)
        .is_some_and(|mode| mode == "--broker")
    {
        std::process::exit(if orkestrator::execution::broker::run_stdio().is_ok() {
            0
        } else {
            1
        });
    }
    if std::env::args_os()
        .nth(1)
        .is_some_and(|mode| mode == "--supervise")
    {
        std::process::exit(orkestrator::execution::supervisor::run())
    }
    orkestrator::run();
}
