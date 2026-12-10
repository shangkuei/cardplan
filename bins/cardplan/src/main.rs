use clap::Parser;

/// cardplan: one CLI for every card plan.
#[derive(Debug, Parser)]
#[command(name = "cardplan", version = cardplan_core::VERSION, about)]
struct Cli {}

fn main() {
    let _cli = Cli::parse();
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap::CommandFactory;

    #[test]
    fn cli_definition_is_valid() {
        Cli::command().debug_assert();
    }
}
