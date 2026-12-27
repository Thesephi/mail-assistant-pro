fn main() {
    mail_assistant_pro::hooks::install_default_policy().unwrap_or_else(|error| panic!("{error}"));
    mail_assistant_pro::real_main();
}
