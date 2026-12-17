use super::*;

/// A trimmed trending row in the current github.com markup (sponsor
/// button first, then the h2 repo link with data-* attributes).
const ROW: &str = r#"
<article class="Box-row">
  <div class="float-right d-flex">
    <a href="/sponsors/Owner" class="Button--secondary">Sponsor</a>
  </div>
  <h2 class="h3 lh-condensed">
    <a data-hydro-click="{&quot;event_type&quot;:&quot;explore.click&quot;}" href="/Owner/cool-repo" data-view-component="true">
      Owner / cool-repo
    </a>
  </h2>
  <p class="col-9 color-fg-muted my-1 pr-4">
    A very cool repo &amp; friends
  </p>
  <div class="f6 color-fg-muted mt-2">
    <span class="d-inline-block ml-0 mr-3">
      <span itemprop="programmingLanguage">Rust</span>
    </span>
    <a href="/Owner/cool-repo/stargazers" class="Link--muted">
      <svg class="octicon octicon-star"></svg>
      12,345
    </a>
    <span class="d-inline-block float-sm-right">
      678 stars today
    </span>
  </div>
</article>
"#;

#[test]
fn parses_a_trending_row() {
    let rows = parse_trending(ROW, 15);
    assert_eq!(rows.len(), 1);
    let r = &rows[0];
    assert_eq!(r["repo"], "Owner/cool-repo");
    assert_eq!(r["url"], "https://github.com/Owner/cool-repo");
    assert_eq!(r["description"], "A very cool repo & friends");
    assert_eq!(r["language"], "Rust");
    assert_eq!(r["stars_total"], 12_345);
    assert_eq!(r["stars_in_period"], 678);
    assert_eq!(r["period"], "today");
}

#[test]
fn parse_count_strips_commas() {
    assert_eq!(parse_count("3,890"), 3890);
    assert_eq!(parse_count(" 42 "), 42);
    assert_eq!(parse_count("junk"), 0);
}

#[test]
fn empty_page_yields_no_rows() {
    assert!(parse_trending("<html><body>nothing</body></html>", 15).is_empty());
}
