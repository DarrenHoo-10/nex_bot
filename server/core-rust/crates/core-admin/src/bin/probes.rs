fn main() -> std::process::ExitCode {
    core_admin::probes::command(&std::env::args_os().skip(1).collect::<Vec<_>>())
}
