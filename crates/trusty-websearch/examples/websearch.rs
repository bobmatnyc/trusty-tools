//! Test-only CLI for trusty-websearch (#12413). Runs one call and exits; it
//! starts no daemon and opens no listening socket.
//!
//! Usage:
//!   cargo run -p trusty-websearch --example websearch -- search <query> [limit]
//!   cargo run -p trusty-websearch --example websearch -- fetch <url> [offset]

use std::process::ExitCode;
use std::time::Instant;

const USAGE: &str = "usage: websearch search <query> [limit] | websearch fetch <url> [offset]";

#[tokio::main]
async fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let number = |index: usize| args.get(index).and_then(|n| n.parse::<usize>().ok());
    let started = Instant::now();
    let outcome = match (args.first().map(String::as_str), args.get(1)) {
        (Some("search"), Some(query)) => search(query, number(2)).await,
        (Some("fetch"), Some(url)) => fetch(url, number(2).unwrap_or(0)).await,
        _ => Err(USAGE.to_owned()),
    };
    eprintln!("({:.2} s)", started.elapsed().as_secs_f64());
    match outcome {
        Ok(()) => ExitCode::SUCCESS,
        Err(message) => {
            eprintln!("{message}");
            ExitCode::FAILURE
        }
    }
}

async fn search(query: &str, limit: Option<usize>) -> Result<(), String> {
    let report = trusty_websearch::search_report(query, limit)
        .await
        .map_err(|e| e.to_string())?;
    for failure in &report.failed {
        eprintln!("engine failed: {failure}");
    }
    for result in report.results {
        let date = result.date.map(|d| format!(" [{d}]")).unwrap_or_default();
        println!("{}. {}{date}\n   {}", result.rank, result.title, result.url);
        if !result.snippet.is_empty() {
            println!("   {}", result.snippet);
        }
        println!("   ({})\n", result.engines.join(", "));
    }
    Ok(())
}

async fn fetch(url: &str, offset: usize) -> Result<(), String> {
    let part = trusty_websearch::fetch(url, offset)
        .await
        .map_err(|e| e.to_string())?;
    println!("{}", part.text);
    Ok(())
}
