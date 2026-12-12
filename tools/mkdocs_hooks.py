"""MkDocs hooks for rewriting repository-relative links in docs/protocol*.md."""

from __future__ import annotations

import re

REPO_BASE = "https://github.com/KilimcininKorOglu/OpenRunner"
PARENT_LINK_RE = re.compile(r"\]\(\.\./((?:tests|tools)/[^)]+)\)")


def _rewrite_repo_link(match: re.Match[str]) -> str:
    rel_path = match.group(1)
    kind = "tree" if rel_path.endswith("/") else "blob"
    return f"]({REPO_BASE}/{kind}/main/{rel_path})"


def on_page_markdown(
    markdown: str,
    *,
    page: object,
    config: object,
    files: object,
) -> str:
    """Rewrite out-of-docs links when building the static site."""
    _ = (config, files)
    file_obj = getattr(page, "file", None)
    src_uri = getattr(file_obj, "src_uri", None)
    if src_uri not in {"protocol.md", "protocol.tr.md"}:
        return markdown

    updated = PARENT_LINK_RE.sub(_rewrite_repo_link, markdown)
    if src_uri == "protocol.md":
        return updated.replace("](protocol.tr.md)", "](../tr/protocol/)")
    return updated.replace("](protocol.md)", "](../../protocol/)")
