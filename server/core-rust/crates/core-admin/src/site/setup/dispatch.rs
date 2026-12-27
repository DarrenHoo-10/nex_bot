{
    #[path = "../setup.rs"]
    mod installer;
    if let [name, verb, dir] = args
        && name == "export" && verb == "--root"
        && installer::idle_export(std::path::Path::new(dir),std::path::Path::new(installer::BASE))
    {
        println!("null");
        return ExitCode::SUCCESS;
    }
    if args.first().is_some_and(|v| v == "install") {
        return installer::entry(&args[1..]);
    }
}
