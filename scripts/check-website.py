"""Check that the static website's relative links, fragments and media resolve."""

from html.parser import HTMLParser
from pathlib import Path
from urllib.parse import unquote, urlsplit

ROOT = Path(__file__).resolve().parent.parent / "website"


class Page(HTMLParser):
    def __init__(self, path):
        super().__init__()
        self.ids = set()
        self.references = []
        self.feed(path.read_text(encoding="utf-8"))

    def handle_starttag(self, tag, attrs):
        self.ids.update(value for key, value in attrs if key == "id")
        self.references.extend(
            value for key, value in attrs if key in {"href", "src", "poster"} and value
        )


pages = {path: Page(path) for path in ROOT.rglob("*.html")}
errors = []
for path, page in pages.items():
    for ref in page.references:
        url = urlsplit(ref)
        if url.scheme or url.netloc:
            continue
        target = (path.parent / unquote(url.path)).resolve() if url.path else path
        if target.is_dir():
            target /= "index.html"
        if not target.is_relative_to(ROOT) or not target.is_file() or not target.stat().st_size:
            errors.append(f"{path.relative_to(ROOT)}: missing {ref}")
        elif url.fragment and (target not in pages or unquote(url.fragment) not in pages[target].ids):
            errors.append(f"{path.relative_to(ROOT)}: missing fragment {ref}")

if errors:
    raise SystemExit("\n".join(errors))
print(f"Verified links and media in {len(pages)} pages.")
