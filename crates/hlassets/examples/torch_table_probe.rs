//! Dev-only: prints a DataTable's rows; DT_TorchLF_DefaultSetup (the lit-torch light setup per
//! environment) by default, or `torch_table_probe <table path> [row substring]`.
use hlassets::{decode::datatable, locate, provider::Provider};

fn main() -> anyhow::Result<()> {
    let p = Provider::for_install(&locate::find_install()?)?;
    let mut args = std::env::args().skip(1);
    let table = args.next().unwrap_or_else(|| "/Game/Environment/Lighting/Blueprints/DT_TorchLF_DefaultSetup".to_owned());
    let filter = args.next().map(|f| f.to_ascii_lowercase());
    for (name, props) in datatable::rows(&p, &table)? {
        if filter.as_ref().is_some_and(|f| !name.to_ascii_lowercase().contains(f)) {
            continue;
        }
        println!("{name}: {props:?}");
    }
    Ok(())
}
