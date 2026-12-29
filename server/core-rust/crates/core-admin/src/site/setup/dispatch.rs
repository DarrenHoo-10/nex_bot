{
    if let [name, verb, dir] = args
        && name == "export" && verb == "--root"
        && [setup::profile::PRODUCTION,setup::profile::DRILL].iter()
            .any(|p|setup::idle_export(std::path::Path::new(dir),std::path::Path::new(p.root)))
    {
        println!("null");
        return ExitCode::SUCCESS;
    }
    if args.first().is_some_and(|v| v == "install") {
        return setup::entry(&args[1..]);
    }
}
