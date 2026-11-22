mod support;
#[test]
fn show() {
    let text = std::fs::read_to_string(std::env::var("IRFILE").unwrap()).unwrap();
    let options = fd_emit::EmitOptions { addr_comments: true, ..fd_emit::EmitOptions::default() };
    println!("{}", support::emit_with(&text, &fd_emit::Facts::default(), &fd_emit::NoNames, options));
    let p = support::prepare(support::parse(&text));
    println!("{}", fd_structure::dump(&p.func, &p.regions));
}
