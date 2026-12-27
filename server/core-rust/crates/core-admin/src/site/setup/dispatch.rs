{
    #[path = "../setup.rs"]
    mod installer;
    if args.first().is_some_and(|v| v == "install") {
        return installer::entry(&args[1..]);
    }
}
