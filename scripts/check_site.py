"""Check the project website and its links without a network connection."""
from html.parser import HTMLParser
from pathlib import Path
import re
import tomllib
from xml.etree import ElementTree

ROOT = Path(__file__).resolve().parents[1]
DOCS = ROOT / "docs"
REPO = "https://github.com/kalinpetrovbg/DiagonalDB"


class Page(HTMLParser):
    def __init__(self):
        super().__init__()
        self.ids = set()
        self.references = set()

    def handle_starttag(self, tag, attrs):
        values = dict(attrs)
        if "id" in values:
            name = values["id"]
            if name in self.ids:
                raise ValueError(f"duplicate id {name}")
            self.ids.add(name)
        for key in ("src", "href"):
            if key in values:
                self.references.add(values[key])
        for name in values.get("aria-controls", "").split():
            self.references.add("#" + name)


def check():
    page = Page()
    page.feed((DOCS / "index.html").read_text(encoding="utf-8"))
    page.close()
    release = tomllib.loads((ROOT / "Cargo.toml").read_text(encoding="utf-8"))["workspace"]["package"]["version"]
    for name in ("SHA256SUMS", f"diagonaldb-{release}-linux-x86_64.tar.gz", f"diagonaldb-{release}-windows-x86_64.zip"):
        if f"{REPO}/releases/download/v{release}/{name}" not in page.references:
            raise ValueError(f"missing release link for {name}")
    for url in page.references:
        if url.startswith("#"):
            if url[1:] not in page.ids:
                raise ValueError(f"unknown fragment {url}")
        elif url.startswith(REPO + "/blob/main/"):
            file, _, fragment = url.removeprefix(REPO + "/blob/main/").partition("#")
            text = (ROOT / file).read_text(encoding="utf-8")
            headings = re.findall(r"^#+ (.+?)$", text, re.MULTILINE)
            if fragment and fragment not in {re.sub(r"[^\w -]", "", h.lower()).replace(" ", "-") for h in headings}:
                raise ValueError(f"unknown heading {url}")
        elif url.startswith("site/"):
            asset = DOCS / url
            if not asset.is_file() or not asset.resolve().is_relative_to((DOCS / "site").resolve()):
                raise ValueError(f"missing local asset {url}")
            if asset.suffix == ".svg":
                ElementTree.parse(asset)
        elif url not in (REPO, "https://kalinpetrovbg.github.io/DiagonalDB/") and not url.startswith(REPO + "/releases/"):
            raise ValueError(f"unexpected website URL {url}")
    print(f"Checked {len(page.ids)} IDs and {len(page.references)} distinct references for {release}.")


if __name__ == "__main__":
    check()
