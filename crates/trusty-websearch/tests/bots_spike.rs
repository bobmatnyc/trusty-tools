//! Day-1 spike (#12413): primp's Safari profile on upstream's 61-page
//! bot-protection set.
//!
//! Why: the port goes ahead with primp only if its Safari leg comes close to
//! upstream's curl_cffi Safari leg (about 28-30/61; 42/61 with fallbacks).
//! What: `SITES` is upstream `tests/bots.py` at ba28252 (Belluxx, MIT). Each
//! page is fetched with 5 workers; a page passes when its phrase occurs in the
//! text, ignoring case. `safari_only_bot_set` uses no fallbacks;
//! `fallback_bot_set` adds upstream's Slack and iMessage-preview agents
//! through a plain (not impersonated) client. Both print a report like
//! upstream's and need the network, so they are ignored by default.
//! Test: `sites_match_upstream_counts` checks the table offline.

use std::sync::Arc;

use tokio::sync::Semaphore;
use tokio::task::JoinSet;
use tokio::time::Instant;
use trusty_websearch::fetch::TIMEOUT;
use trusty_websearch::{FALLBACK_AGENTS, FetchError, Identity, Page, fetch_page};

const WORKERS: usize = 5;
const MAX_REASON: usize = 76;

type Sites = &'static [(&'static str, &'static str)];

/// (URL, phrase from the page's own content), by bot-detection system.
#[rustfmt::skip]
const SITES: &[(&str, Sites)] = &[
    ("Cloudflare", &[
        ("https://stackoverflow.com/questions/11227809/why-is-processing-a-sorted-array-faster-than-processing-an-unsorted-array", "branch prediction"),
        ("https://www.npmjs.com/package/react", "JavaScript library"),
        ("https://www.glassdoor.com/Overview/Working-at-Google-EI_IE9079.11,17.htm", "Google"),
        ("https://www.crunchbase.com/organization/anthropic", "Anthropic"),
        ("https://www.economist.com/the-world-in-brief", "world in brief"),
        ("https://www.scrapingcourse.com/cloudflare-challenge", "You bypassed the Cloudflare challenge"),
        ("https://www.indeed.com/jobs?q=python+developer", "Python Developer"),
        ("https://medium.com/tag/programming", "Programming"),
        ("https://genius.com/Queen-bohemian-rhapsody-lyrics", "Galileo"),
        ("https://www.coinbase.com/price/bitcoin", "About Bitcoin"),
        ("https://www.trovaprezzi.it/prezzo_ferramenta_scheda_caldaia_baxi.aspx", "Baxi"),
        ("https://www.idealista.it/", "appartamenti"),
        ("https://www.researchgate.net/topic/Machine-Learning", "Machine Learning"),
        ("https://www.quora.com/What-is-Python", "programming language"),
        ("https://www.mediaworld.it/", "Elettrodomestici"),
        ("https://www.manomano.it/", "fai da te"),
    ]),
    ("Akamai", &[
        ("https://www.nike.com/w/mens-shoes-nik1zy7ok", "Sneakers"),
        ("https://www.adidas.com/us/men-shoes", "Shoes"),
        ("https://www.homedepot.com/b/Tools-Power-Tools/N-5yc1vZc298", "Power Tools"),
        ("https://www.ebay.com/sch/i.html?_nkw=lego", "LEGO"),
        ("https://www.delta.com/us/en/flight-deals/overview", "Flight Deals"),
        ("https://www.washingtonpost.com/technology/", "Technology"),
        ("https://www.sec.gov/cgi-bin/browse-edgar?action=getcompany&CIK=0000320193&type=10-K", "Apple Inc"),
        ("https://www.idealo.it/", "Confronta"),
    ]),
    ("DataDome", &[
        ("https://www.leboncoin.fr/recherche?text=velo", "Annonces"),
        ("https://www.nytimes.com/section/technology", "Technology"),
        ("https://www.thefork.com/restaurants/paris-c415144", "restaurant"),
        ("https://www.etsy.com/search?q=ceramic+mug", "mug"),
        ("https://www.tripadvisor.com/Tourism-g187791-Rome_Lazio-Vacations.html", "Rome"),
        ("https://www.yelp.com/search?find_desc=pizza&find_loc=New+York%2C+NY", "Pizza"),
        ("https://www.reuters.com/technology/", "Technology"),
        ("https://www.g2.com/products/slack/reviews", "Slack"),
        ("https://www.subito.it/annunci-italia/vendita/usato/?q=caldaia", "annunci"),
        ("https://www.leroymerlin.it/", "Giardino"),
        ("https://www.immobiliare.it/vendita-case/roma/", "Roma"),
    ]),
    ("PerimeterX", &[
        ("https://www.zillow.com/seattle-wa/", "Homes For Sale"),
        ("https://www.walmart.com/search?q=lego", "LEGO"),
        ("https://www.fiverr.com/search/gigs?query=logo+design", "logo design"),
        ("https://www.bloomberg.com/quote/AAPL:US", "Apple"),
        ("https://seekingalpha.com/symbol/AAPL", "Apple"),
        ("https://www.skyscanner.net/flights-to/rome/cheap-flights-to-rome.html", "Flights to Rome"),
    ]),
    ("Kasada", &[
        ("https://arcteryx.com/us/en/c/mens/shell-jackets", "Jacket"),
        ("https://www.realestate.com.au/buy/in-sydney,+nsw+2000/list-1", "Sydney"),
        ("https://www.chewy.com/b/dog-food-332", "Dog Food"),
    ]),
    ("AWS WAF", &[
        ("https://www.imdb.com/title/tt0111161/", "Shawshank"),
        ("https://www.trustpilot.com/review/www.amazon.com", "TrustScore"),
        ("https://www.redfin.com/city/16163/WA/Seattle", "Seattle"),
    ]),
    ("Imperva", &[
        ("https://www.pokemoncenter.com/category/plush", "Plush"),
        ("https://www.coles.com.au/browse/fruit-vegetables", "Fruit"),
    ]),
    ("Anubis", &[
        ("https://lore.kernel.org/lkml/", "PATCH"),
        ("https://sourceware.org/bugzilla/describecomponents.cgi?product=glibc", "libc"),
        ("https://trac.ffmpeg.org/wiki/Encode/H.264", "libx264"),
    ]),
    ("Fastly", &[
        ("https://www.jstor.org/subject/computerscience", "Computer Science"),
    ]),
    ("In-house", &[
        ("https://www.reddit.com/r/programming/", "/r/programming/comments/"),
        ("https://www.linkedin.com/company/microsoft", "followers"),
        ("https://www.amazon.com/s?k=mechanical+keyboard", "results for"),
        ("https://www.amazon.it/s?k=scheda+caldaia+baxi", "Baxi"),
        ("https://www.google.com/search?q=wikipedia", "wikipedia.org"),
        ("https://www.bing.com/search?q=wikipedia", "wikipedia.org"),
        ("https://duckduckgo.com/html/?q=wikipedia", "wikipedia.org"),
        ("https://www.expedia.com/Rome-Hotels.d179899.Travel-Guide-Hotels", "Rome"),
    ]),
];

#[derive(Clone, Copy)]
enum Mode {
    SafariOnly,
    WithFallbacks,
}

/// Upstream `fetch` with FALLBACKS on: Safari first; on a refusal, a
/// bot-check marker or a sparse page, try each agent and keep its page only
/// if its text is longer. Shares one deadline across all attempts.
async fn with_fallbacks(url: &str) -> Result<Page, String> {
    let deadline = Instant::now() + TIMEOUT;
    let (page, refusal) = match fetch_page(Identity::Safari, url, deadline).await {
        Ok(page) if page.bot_check => (None, "blocked by a bot check".to_owned()),
        Ok(page) if !page.sparse => return Ok(page),
        Ok(page) => (Some(page), String::new()),
        Err(error) if error.is_refusal() => (None, error.to_string()),
        Err(error) => return Err(error.to_string()),
    };
    let floor = page.as_ref().map_or(0, |p| p.text.chars().count());
    for agent in FALLBACK_AGENTS {
        match fetch_page(Identity::Agent(agent), url, deadline).await {
            Ok(other) if !other.bot_check && other.text.chars().count() > floor => {
                return Ok(other);
            }
            _ => {}
        }
    }
    page.ok_or(refusal)
}

/// Why the fetch failed, or `None` if the page's text has the phrase.
async fn failure(mode: Mode, url: &'static str, phrase: &'static str) -> Option<String> {
    let fetched = match mode {
        Mode::SafariOnly => fetch_page(Identity::Safari, url, Instant::now() + TIMEOUT)
            .await
            .map_err(|e: FetchError| e.to_string()),
        Mode::WithFallbacks => with_fallbacks(url).await,
    };
    let text = match fetched {
        Ok(page) => page.text,
        Err(reason) => {
            return Some(
                reason
                    .trim_start_matches("could not load the page: ")
                    .to_owned(),
            );
        }
    };
    if text.to_lowercase().contains(&phrase.to_lowercase()) {
        return None;
    }
    let flat = text.split_whitespace().collect::<Vec<_>>().join(" ");
    Some(if flat.is_empty() {
        "empty page".to_owned()
    } else {
        format!("got \"{flat}\"")
    })
}

fn host(url: &str) -> String {
    url::Url::parse(url)
        .ok()
        .and_then(|u| {
            u.host_str()
                .map(|h| h.trim_start_matches("www.").to_owned())
        })
        .unwrap_or_else(|| url.to_owned())
}

/// Runs the set and prints upstream's report shape; returns the pass count.
async fn run(mode: Mode) -> usize {
    let started = std::time::Instant::now();
    let total: usize = SITES.iter().map(|(_, sites)| sites.len()).sum();
    let workers = Arc::new(Semaphore::new(WORKERS));
    let mut jobs = JoinSet::new();
    for (system_index, (_, sites)) in SITES.iter().enumerate() {
        for (site_index, (url, phrase)) in sites.iter().enumerate() {
            let workers = Arc::clone(&workers);
            jobs.spawn(async move {
                let _permit = workers.acquire_owned().await;
                (system_index, site_index, failure(mode, url, phrase).await)
            });
        }
    }
    let mut reasons: Vec<Vec<Option<String>>> = SITES
        .iter()
        .map(|(_, sites)| vec![None; sites.len()])
        .collect();
    while let Some(joined) = jobs.join_next().await {
        let (system, site, reason) = joined.expect("spike job does not panic");
        reasons[system][site] = reason;
    }

    println!("Fetching {total} pages behind bot detection\n");
    let mut failed = Vec::new();
    for ((system, sites), results) in SITES.iter().zip(&reasons) {
        let marks: String = results
            .iter()
            .map(|r| if r.is_none() { '+' } else { 'x' })
            .collect();
        let passed = results.iter().filter(|r| r.is_none()).count();
        println!("  {system:<12}{marks:<17} {passed}/{}", sites.len());
        for ((url, _), reason) in sites.iter().zip(results) {
            if let Some(reason) = reason {
                failed.push((system, host(url), reason.clone()));
            }
        }
    }
    println!("\nFailed ({})\n", failed.len());
    for (system, site, reason) in &failed {
        let reason = if reason.chars().count() <= MAX_REASON {
            reason.clone()
        } else {
            format!(
                "{}...\"",
                reason.chars().take(MAX_REASON - 4).collect::<String>()
            )
        };
        println!("  {system:<12}{site:<20}{reason}");
    }
    let passed = total - failed.len();
    println!("\nScore: {passed}/{total} ({}%)", passed * 100 / total);
    println!("Wall time: {:.1} s", started.elapsed().as_secs_f64());
    passed
}

#[test]
fn sites_match_upstream_counts() {
    let counts: Vec<(&str, usize)> = SITES.iter().map(|(s, sites)| (*s, sites.len())).collect();
    assert_eq!(
        counts,
        [
            ("Cloudflare", 16),
            ("Akamai", 8),
            ("DataDome", 11),
            ("PerimeterX", 6),
            ("Kasada", 3),
            ("AWS WAF", 3),
            ("Imperva", 2),
            ("Anubis", 3),
            ("Fastly", 1),
            ("In-house", 8),
        ]
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 5)]
#[ignore = "network: day-1 spike"]
async fn safari_only_bot_set() {
    let passed = run(Mode::SafariOnly).await;
    assert!(
        passed > 0,
        "no page loaded: the run measured the network, not primp"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 5)]
#[ignore = "network: day-1 spike"]
async fn fallback_bot_set() {
    let passed = run(Mode::WithFallbacks).await;
    assert!(
        passed > 0,
        "no page loaded: the run measured the network, not primp"
    );
}
