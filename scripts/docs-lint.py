#!/usr/bin/env python3
"""Dependency-free linter for the NodeStone documentation.

Usage (from the repository root):

    python3 scripts/docs-lint.py
    python3 scripts/docs-lint.py --strict
    python3 scripts/docs-lint.py --only link-check
    python3 scripts/docs-lint.py --list

Only the standard library is used: argparse, pathlib, re and sys.
"""

import argparse
import re
import sys
from pathlib import Path

# Maximum line counts per document.  Mirrors the convention section of
# docs/README.md.  Keys are repository-relative POSIX paths; a key containing
# "*" expands to every matching Markdown file.
LINE_BUDGETS = {
    "README.md": 110,
    "docs/README.md": 60,
    "docs/launcher-integration.md": 120,
    "docs/c-api.md": 320,
    "docs/seeding.md": 90,
    "docs/building.md": 300,
    "docs/release-playbook.md": 300,
    "docs/reproducible-build.md": 450,
    "docs/libtorrent-patch.md": 620,
    "bindings/dotnet/README.md": 160,
    "bindings/java/README.md": 160,
    "bindings/test-fixtures/seeding/README.md": 60,
    "docs/design/*.md": 300,
    "cmake/fork-pending/README.md": 120,
}

# Budgets recorded as debt: exceeding them is a warning, not an error, until
# the document is reworked.
DEFERRED_BUDGETS = {
    "docs/reproducible-build.md",
}

# Documents that must end with the SDK/check-date footer.
FOOTER_REQUIRED = (
    "docs/README.md",
    "docs/launcher-integration.md",
    "docs/c-api.md",
    "docs/seeding.md",
    "docs/building.md",
    "docs/design/*.md",
    "bindings/*/README.md",
)

# CJK ratio scopes: (label, minimum ratio, finding level, patterns).
CJK_SCOPES = (
    (
        "user-facing",
        0.85,
        "error",
        (
            "README.md",
            "docs/README.md",
            "docs/launcher-integration.md",
            "docs/c-api.md",
            "docs/seeding.md",
            "bindings/*/README.md",
        ),
    ),
    (
        "maintainer",
        0.70,
        "warn",
        (
            "docs/building.md",
            "docs/libtorrent-patch.md",
            "docs/release-playbook.md",
            "docs/reproducible-build.md",
            "docs/design/*.md",
        ),
    ),
)

# Markdown documents that are linted at all (budgets may add more).
DOC_PATTERNS = (
    "README.md",
    "docs/*.md",
    "docs/design/*.md",
    "bindings/*/README.md",
    "bindings/test-fixtures/seeding/README.md",
    "cmake/fork-pending/README.md",
)

FENCE_LANGUAGES = (
    "c",
    "cpp",
    "csharp",
    "java",
    "bash",
    "cmake",
    "json",
    "text",
    "markdown",
)
FENCE_RE = re.compile(r"^( {0,3})(`{3,})(.*)$")
HEADING_RE = re.compile(r"^( {0,3})(#{1,6})[ \t]+(.*)$")
EXPLICIT_ANCHOR_RE = re.compile(
    r"""<a\b[^>]*\bid\s*=\s*["']([^"']+)["']""", re.IGNORECASE
)
CJK_RE = re.compile(
    "[\u3400-\u4dbf\u4e00-\u9fff\uf900-\ufaff\U00020000-\U0002fa1f]"
)
LATIN_RE = re.compile(r"[A-Za-z]")
WORD_RE = re.compile("[A-Za-z]+(?:['\u2019-][A-Za-z]+)*")
CODE_SPAN_RE = re.compile(r"(`+)([^\n]+?)\1")
# Table rows and headings are reference material, not prose: the CJK ratio is
# measured over running text only.
TABLE_LINE_RE = re.compile(r"^\s*\|")
LINK_TARGET_ONLY_RE = re.compile(r"\]\([^)\n]*\)")
# ASCII word boundaries so a version immediately after CJK text still matches.
VERSION_RE = re.compile(r"\b0\.\d+\.\d+\b", re.ASCII)
# A bare version literal is only a defect when it states the current version;
# historical citations ("SDK 0.3.0 的 d14e31c ...") are legitimate.
VERSION_CLAIM_RE = re.compile(
    r"适用 SDK|当前版本|最新版本|SDK 版本|版本号|sdk_version"
)
FOOTER_RE = re.compile(r"^适用 SDK .+ · 最后核对 \d{4}-\d{2}-\d{2}$")
FOOTER_EXAMPLE = "适用 SDK <SDK 版本> · 最后核对 YYYY-MM-DD"
ERROR_TABLE_ROW_RE = re.compile(
    r"^\s*\|\s*`(NS_ERROR_[A-Z0-9_]+)`\s*\|\s*"
    r"(-?(?:0[xX][0-9A-Fa-f]+|\d+))\s*\|"
)

SKIP_SCHEMES = ("http://", "https://", "mailto:")
C_API_REL = "include/nodestone/c_api.h"
TYPES_REL = "include/nodestone/types.h"
DOC_C_API_REL = "docs/c-api.md"

RULES = (
    ("line-budget", "error", "per-file maximum line counts"),
    ("code-fence", "error", "paired fences with an allowed info string"),
    ("cjk-ratio", "error/warn", "CJK-to-Latin character ratio"),
    ("english-paragraph", "error", "English-only prose paragraphs"),
    ("link-check", "error", "local link files and anchors resolve"),
    ("error-codes", "error", "C ABI error codes match docs/c-api.md"),
    ("version-literal", "warn", "bare 0.x.y version literals"),
    ("footer", "warn", "required SDK footer line"),
)
RULE_IDS = tuple(rule for rule, _, _ in RULES)

_GLOB_CACHE = {}


def is_reference_line(line):
    """True for table rows and headings, which are excluded from the ratio."""
    return TABLE_LINE_RE.match(line) is not None or HEADING_RE.match(line) is not None


def budget_level(pattern):
    return "warn" if pattern in DEFERRED_BUDGETS else "error"


def deferred_note(pattern):
    return " (deferred)" if pattern in DEFERRED_BUDGETS else ""


def has_glob(pattern):
    return any(char in pattern for char in "*?[")


def glob_matches(path, pattern):
    """Match a relative POSIX path against a small glob (only '*' and '?')."""
    if not has_glob(pattern):
        return path == pattern
    regex = _GLOB_CACHE.get(pattern)
    if regex is None:
        parts = []
        for char in pattern:
            if char == "*":
                parts.append("[^/]*")
            elif char == "?":
                parts.append("[^/]")
            else:
                parts.append(re.escape(char))
        regex = re.compile("^" + "".join(parts) + "$")
        _GLOB_CACHE[pattern] = regex
    return regex.match(path) is not None


def slugify(heading):
    """GitHub-style heading slug: lower-case, spaces to '-', drop punctuation."""
    text = heading.strip().lower()
    text = re.sub(r"\s", "-", text)
    return re.sub(r"[^\w\-]", "", text, flags=re.UNICODE)


def _is_hex(char):
    return char in "0123456789abcdefABCDEF"


def percent_decode(text):
    """Decode %XX escapes (UTF-8), leaving malformed escapes untouched."""
    out = []
    index = 0
    length = len(text)
    while index < length:
        if (
            text[index] == "%"
            and index + 2 < length
            and _is_hex(text[index + 1])
            and _is_hex(text[index + 2])
        ):
            raw = bytearray()
            while (
                index + 2 < length
                and text[index] == "%"
                and _is_hex(text[index + 1])
                and _is_hex(text[index + 2])
            ):
                raw.append(int(text[index + 1:index + 3], 16))
                index += 3
            out.append(raw.decode("utf-8", "replace"))
        else:
            out.append(text[index])
            index += 1
    return "".join(out)


def percent_encode(text):
    """Percent-encode everything except unreserved ASCII characters."""
    keep = (
        "ABCDEFGHIJKLMNOPQRSTUVWXYZ"
        "abcdefghijklmnopqrstuvwxyz"
        "0123456789-_"
    )
    out = []
    for byte in text.encode("utf-8"):
        char = chr(byte)
        if char in keep:
            out.append(char)
        else:
            out.append("%%%02X" % byte)
    return "".join(out)


def anchor_resolves(anchor, slugs, ids):
    """True when a fragment matches a heading slug or an explicit <a id>."""
    if not anchor:
        return True
    raw = anchor
    decoded = percent_decode(anchor)
    candidates = (raw, decoded)
    for candidate in candidates:
        if candidate in ids:
            return True
    lowered_ids = {value.lower() for value in ids}
    for candidate in candidates:
        if candidate.lower() in lowered_ids:
            return True
    for candidate in candidates:
        if candidate.lower() in slugs:
            return True
    anchor_lower = raw.lower()
    for slug in slugs:
        if percent_encode(slug).lower() == anchor_lower:
            return True
    return False


def front_matter_end(lines):
    """Return the index just past a leading YAML front-matter block."""
    if not lines or lines[0].strip() != "---":
        return 0
    for index in range(1, len(lines)):
        if lines[index].strip() in ("---", "..."):
            return index + 1
    return 0


def scan_fences(lines):
    """Return (per-line inside-fence mask, issues).

    An opening fence must carry an allow-listed info string.  A bare ``` is
    reported at its opening line; an unclosed fence is reported at EOF.
    """
    mask = [False] * len(lines)
    issues = []
    opened_at = None
    opened_ticks = 0
    allowed = ", ".join(FENCE_LANGUAGES)
    for index, line in enumerate(lines):
        match = FENCE_RE.match(line)
        if opened_at is None:
            if match is None:
                continue
            mask[index] = True
            info = match.group(3).strip()
            opened_at = index + 1
            opened_ticks = len(match.group(2))
            if not info:
                issues.append(
                    (
                        opened_at,
                        "opening code fence has no language; expected one of: "
                        + allowed,
                    )
                )
            else:
                language = info.split()[0]
                if language not in FENCE_LANGUAGES:
                    issues.append(
                        (
                            opened_at,
                            "unsupported code-fence language %r; expected one "
                            "of: %s" % (language, allowed),
                        )
                    )
        else:
            mask[index] = True
            if (
                match is not None
                and not match.group(3).strip()
                and len(match.group(2)) >= opened_ticks
            ):
                opened_at = None
    if opened_at is not None:
        issues.append(
            (
                len(lines) + 1,
                "unclosed code fence (opened at line %d)" % opened_at,
            )
        )
    return mask, issues


def parse_link_target(line, start):
    """Parse the target of a ]( ... ) link starting at 'start'.

    Returns (target, end_index) or None when the closing ')' is missing.
    Supports <angle-bracket targets> and an optional "title".
    """
    index = start
    length = len(line)
    while index < length and line[index] in " \t":
        index += 1
    if index < length and line[index] == "<":
        end_angle = line.find(">", index + 1)
        if end_angle < 0:
            return None
        target = line[index + 1:end_angle]
        close = line.find(")", end_angle + 1)
        if close < 0:
            return None
        return target, close + 1
    depth = 0
    cursor = index
    while cursor < length:
        char = line[cursor]
        if char == "(":
            depth += 1
        elif char == ")":
            if depth == 0:
                break
            depth -= 1
        cursor += 1
    if cursor >= length:
        return None
    raw = line[index:cursor].strip()
    if not raw:
        return "", cursor + 1
    parts = raw.split(None, 1)
    target = parts[0]
    if len(parts) == 2 and parts[1][:1] in "\"'":
        # A "title" after the URL: keep just the URL.
        pass
    return target, cursor + 1


def iter_link_targets(line):
    """Yield raw targets of inline ](target) links found on one line."""
    position = 0
    while True:
        close = line.find("](", position)
        if close < 0:
            return
        open_bracket = line.rfind("[", 0, close)
        if open_bracket < 0:
            position = close + 2
            continue
        parsed = parse_link_target(line, close + 2)
        if parsed is None:
            position = close + 2
            continue
        target, end = parsed
        if target:
            yield target
        position = max(end, close + 2)


def mask_comments(lines):
    """Blank C/C++ comments while preserving line numbers and line count."""
    text = "\n".join(lines)
    text = re.sub(
        r"/\*.*?\*/",
        lambda match: "\n" * match.group(0).count("\n"),
        text,
        flags=re.S,
    )
    text = re.sub(r"//[^\n]*", "", text)
    return text.splitlines()


def camel_to_snake(name):
    step = re.sub(r"(.)([A-Z][a-z]+)", r"\1_\2", name)
    return re.sub(r"([a-z0-9])([A-Z])", r"\1_\2", step).upper()


def cxx_abi_candidates(name):
    """Possible NS_ERROR_* names for a C++ ErrorCode enumerator."""
    snake = camel_to_snake(name)
    candidates = ["NS_ERROR_" + snake]
    if snake.endswith("_ERROR") and snake != "ERROR":
        candidates.append("NS_ERROR_" + snake[:-len("_ERROR")])
    return candidates


def snake_to_pascal(name):
    return "".join(
        part[:1].upper() + part[1:].lower()
        for part in name.split("_")
        if part
    )


def version_inside_longer_number(line, start, end):
    """True for 0.x.y inside a dotted quad such as 127.0.0.1."""
    if start >= 2 and line[start - 1] == "." and line[start - 2].isdigit():
        return True
    if end + 1 < len(line) and line[end] == "." and line[end + 1].isdigit():
        return True
    return False


def version_inside_sha_token(line, start, end):
    """Defensive guard: never report a version inside a 7-40 char hex run."""
    left = start
    while left > 0 and (line[left - 1].isalnum() or line[left - 1] in "._-"):
        left -= 1
    right = end
    while right < len(line) and (
        line[right].isalnum() or line[right] in "._-"
    ):
        right += 1
    token = line[left:right]
    return re.fullmatch(r"[0-9a-fA-F]{7,40}", token) is not None


def all_doc_patterns():
    patterns = list(DOC_PATTERNS)
    patterns.extend(LINE_BUDGETS)
    patterns.extend(FOOTER_REQUIRED)
    for _, _, _, scoped in CJK_SCOPES:
        patterns.extend(scoped)
    unique = []
    for pattern in patterns:
        if pattern not in unique:
            unique.append(pattern)
    return unique


class Linter:
    def __init__(self, root, only=None):
        self.root = root
        self.only = set(only) if only else None
        self.findings = []
        self.docs = {}
        self._lines = {}
        self._fences = {}
        self._links = {}

    def enabled(self, rule):
        return self.only is None or rule in self.only

    def add(self, rel_path, line, level, rule, message):
        if not self.enabled(rule):
            return
        self.findings.append((rel_path, int(line), level, rule, message))

    def relative(self, path):
        try:
            return path.relative_to(self.root).as_posix()
        except ValueError:
            return path.as_posix()

    def get_lines(self, path):
        try:
            key = str(path.resolve())
        except (OSError, RuntimeError):
            key = str(path)
        if key not in self._lines:
            try:
                text = path.read_text(encoding="utf-8", errors="replace")
            except OSError:
                self._lines[key] = None
            else:
                self._lines[key] = text.splitlines()
        return self._lines[key]

    def fence_info(self, path, lines):
        try:
            key = str(path.resolve())
        except (OSError, RuntimeError):
            key = str(path)
        if key not in self._fences:
            self._fences[key] = scan_fences(lines)
        return self._fences[key]

    def discover(self):
        for pattern in all_doc_patterns():
            if has_glob(pattern):
                for path in sorted(self.root.glob(pattern)):
                    if path.is_file():
                        self.docs[self.relative(path)] = path
            else:
                path = self.root / pattern
                if path.is_file():
                    self.docs[self.relative(path)] = path

    def run(self):
        self.discover()
        checks = (
            ("line-budget", self.check_line_budget),
            ("code-fence", self.check_code_fences),
            ("cjk-ratio", self.check_cjk_ratios),
            ("english-paragraph", self.check_english_paragraphs),
            ("link-check", self.check_links),
            ("error-codes", self.check_error_codes),
            ("version-literal", self.check_version_literals),
            ("footer", self.check_footers),
        )
        for rule, check in checks:
            if self.enabled(rule):
                check()
        self.findings.sort(key=lambda item: (item[0], item[1], item[3], item[4]))
        return self.findings

    # -- 1. line-budget -----------------------------------------------------

    def check_line_budget(self):
        for pattern, budget in LINE_BUDGETS.items():
            if has_glob(pattern):
                for rel_path in sorted(self.docs):
                    if not glob_matches(rel_path, pattern):
                        continue
                    lines = self.get_lines(self.docs[rel_path])
                    if lines is None:
                        self.add(
                            rel_path,
                            1,
                            "error",
                            "line-budget",
                            "document could not be read (line budget %d)" % budget,
                        )
                    elif len(lines) > budget:
                        self.add(
                            rel_path,
                            budget + 1,
                            budget_level(pattern),
                            "line-budget",
                            "%d lines exceeds the %d-line budget"
                            % (len(lines), budget)
                            + deferred_note(pattern),
                        )
                continue
            path = self.root / pattern
            if not path.is_file():
                self.add(
                    pattern,
                    1,
                    "error",
                    "line-budget",
                    "required document is missing (line budget %d)" % budget,
                )
                continue
            lines = self.get_lines(path)
            if lines is None:
                self.add(
                    pattern,
                    1,
                    "error",
                    "line-budget",
                    "document could not be read (line budget %d)" % budget,
                )
            elif len(lines) > budget:
                self.add(
                    pattern,
                    budget + 1,
                    budget_level(pattern),
                    "line-budget",
                    "%d lines exceeds the %d-line budget"
                    % (len(lines), budget)
                    + deferred_note(pattern),
                )

    # -- 2. code-fence ------------------------------------------------------

    def check_code_fences(self):
        for rel_path in sorted(self.docs):
            path = self.docs[rel_path]
            lines = self.get_lines(path)
            if lines is None:
                continue
            _, issues = self.fence_info(path, lines)
            for line_number, message in issues:
                self.add(
                    rel_path, line_number, "error", "code-fence", message
                )

    # -- 3. cjk-ratio -------------------------------------------------------

    def cjk_scope(self, rel_path):
        for label, threshold, level, patterns in CJK_SCOPES:
            if any(glob_matches(rel_path, pattern) for pattern in patterns):
                return label, threshold, level
        return None

    def check_cjk_ratios(self):
        for rel_path in sorted(self.docs):
            scope = self.cjk_scope(rel_path)
            if scope is None:
                continue
            lines = self.get_lines(self.docs[rel_path])
            if lines is None:
                continue
            mask, _ = self.fence_info(self.docs[rel_path], lines)
            text = "\n".join(
                ""
                if mask[index] or is_reference_line(line)
                else line
                for index, line in enumerate(lines)
            )
            text = CODE_SPAN_RE.sub("", text)
            text = LINK_TARGET_ONLY_RE.sub("]", text)
            cjk = len(CJK_RE.findall(text))
            latin = len(WORD_RE.findall(text))
            total = cjk + latin
            if total == 0:
                continue
            ratio = cjk / total
            label, threshold, level = scope
            if ratio < threshold:
                self.add(
                    rel_path,
                    1,
                    level,
                    "cjk-ratio",
                    "CJK ratio %.2f is below %.2f for %s documentation "
                    "(%d CJK, %d Latin)"
                    % (ratio, threshold, label, cjk, latin),
                )

    # -- 4. english-paragraph ----------------------------------------------

    def check_english_paragraphs(self):
        for rel_path in sorted(self.docs):
            path = self.docs[rel_path]
            lines = self.get_lines(path)
            if lines is None:
                continue
            mask, _ = self.fence_info(path, lines)
            start = front_matter_end(lines)
            block = []
            block_start = 0
            for index, line in enumerate(lines):
                if index < start or mask[index] or not line.strip():
                    if block:
                        self.report_paragraph(
                            rel_path, block_start, block
                        )
                        block = []
                    continue
                if not block:
                    block_start = index + 1
                block.append(line)
            if block:
                self.report_paragraph(rel_path, block_start, block)

    def report_paragraph(self, rel_path, line_number, block):
        text = "\n".join(block)
        if CJK_RE.search(text):
            return
        words = WORD_RE.findall(text)
        if len(words) < 40:
            return
        if text.lstrip().startswith("|"):
            return
        non_space = len(re.sub(r"\s", "", text))
        inside_code = 0
        for match in CODE_SPAN_RE.finditer(text):
            inside_code += len(re.sub(r"\s", "", match.group(2)))
        if non_space and inside_code * 4 >= non_space:
            return
        self.add(
            rel_path,
            line_number,
            "error",
            "english-paragraph",
            "English-only paragraph (%d words) with no CJK text"
            % len(words),
        )

    # -- 5. link-check ------------------------------------------------------

    def check_links(self):
        for rel_path in sorted(self.docs):
            path = self.docs[rel_path]
            lines = self.get_lines(path)
            if lines is None:
                continue
            mask, _ = self.fence_info(path, lines)
            for index, line in enumerate(lines):
                if mask[index]:
                    continue
                for target in iter_link_targets(line):
                    self.check_link(rel_path, path, index + 1, target)

    def check_link(self, rel_path, doc_path, line_number, target):
        lowered = target.lower()
        if lowered.startswith(SKIP_SCHEMES) or target.startswith("#"):
            return
        raw_path, _, anchor = target.partition("#")
        raw_path = raw_path.strip()
        if not raw_path:
            return
        resolved = None
        for candidate in (raw_path, percent_decode(raw_path)):
            if not candidate:
                continue
            possible = doc_path.parent / candidate
            # Directories are valid link targets (for example design/).
            if possible.exists():
                resolved = possible
                break
        if resolved is None:
            self.add(
                rel_path,
                line_number,
                "error",
                "link-check",
                "link target does not exist: %s" % raw_path,
            )
            return
        if not anchor:
            return
        if resolved.suffix.lower() != ".md" or not resolved.is_file():
            return
        anchors = self.link_anchors(resolved)
        if anchors is None:
            return
        slugs, ids = anchors
        if not anchor_resolves(anchor, slugs, ids):
            self.add(
                rel_path,
                line_number,
                "error",
                "link-check",
                "link anchor '#%s' does not resolve in %s"
                % (anchor, self.relative(resolved)),
            )

    def link_anchors(self, path):
        try:
            key = str(path.resolve())
        except (OSError, RuntimeError):
            key = str(path)
        if key in self._links:
            return self._links[key]
        lines = self.get_lines(path)
        if lines is None:
            self._links[key] = None
            return None
        mask, _ = self.fence_info(path, lines)
        slugs = set()
        ids = set()
        for index, line in enumerate(lines):
            if mask[index]:
                continue
            heading = HEADING_RE.match(line)
            if heading:
                text = heading.group(3).strip()
                text = re.sub(r"\s+#+\s*$", "", text).strip()
                slugs.add(slugify(text))
            for match in EXPLICIT_ANCHOR_RE.finditer(line):
                ids.add(match.group(1))
        result = (slugs, ids)
        self._links[key] = result
        return result

    # -- 6. error-codes -----------------------------------------------------

    def parse_c_api_codes(self, path):
        lines = self.get_lines(path)
        if lines is None:
            return None
        lines = mask_comments(lines)
        codes = {}
        in_enum = False
        integer = r"-?(?:0[xX][0-9A-Fa-f]+|\d+)"
        macro_re = re.compile(
            r"\s*#\s*define\s+(NS_ERROR_[A-Za-z0-9_]+)\s+"
            r"\(?\s*(" + integer + r")\s*\)?(?![0-9A-Za-z_])"
        )
        enum_re = re.compile(
            r"\b(NS_(?:ERROR_)?[A-Z0-9_]+)\s*=\s*(" + integer + r")"
        )
        for number, line in enumerate(lines, 1):
            macro = macro_re.match(line)
            if macro:
                name = macro.group(1)
                if not name.endswith("_CAPACITY"):
                    codes[name] = (int(macro.group(2), 0), number)
            if not in_enum:
                if re.search(r"\benum\s+NodestoneErrorCode\b", line):
                    in_enum = True
                else:
                    continue
            for match in enum_re.finditer(line):
                name = match.group(1)
                if name == "NS_OK":
                    continue
                codes[name] = (int(match.group(2), 0), number)
            if "}" in line:
                in_enum = False
        return codes

    def parse_cxx_error_codes(self, path):
        lines = self.get_lines(path)
        if lines is None:
            return None
        lines = mask_comments(lines)
        codes = {}
        in_enum = False
        integer = r"-?(?:0[xX][0-9A-Fa-f]+|\d+)"
        enumerator_re = re.compile(
            r"\b([A-Za-z_]\w*)\s*=\s*(" + integer + r")\s*,?"
        )
        for number, line in enumerate(lines, 1):
            if not in_enum:
                if re.search(r"\benum\s+class\s+ErrorCode\b[^{]*\{", line):
                    in_enum = True
                else:
                    continue
            for match in enumerator_re.finditer(line):
                codes[match.group(1)] = (int(match.group(2), 0), number)
            if "}" in line:
                in_enum = False
        return codes

    def parse_error_table(self, path):
        lines = self.get_lines(path)
        if lines is None:
            return None
        rows = {}
        for number, line in enumerate(lines, 1):
            match = ERROR_TABLE_ROW_RE.match(line)
            if match:
                name = match.group(1)
                if name not in rows:
                    rows[name] = (int(match.group(2), 0), number)
        return rows

    def check_error_codes(self):
        c_api = self.parse_c_api_codes(self.root / C_API_REL)
        types = self.parse_cxx_error_codes(self.root / TYPES_REL)
        table = self.parse_error_table(self.root / DOC_C_API_REL)
        if c_api is None:
            self.add(
                C_API_REL,
                1,
                "error",
                "error-codes",
                "header is missing or unreadable; cannot verify the "
                "error-code table",
            )
        if types is None:
            self.add(
                TYPES_REL,
                1,
                "error",
                "error-codes",
                "header is missing or unreadable; cannot verify the "
                "error-code table",
            )
        if table is None:
            self.add(
                DOC_C_API_REL,
                1,
                "error",
                "error-codes",
                "document is missing or unreadable; cannot verify the "
                "error-code table",
            )
        if c_api is not None:
            self.check_binding_mentions(c_api)
        if c_api is None or types is None or table is None:
            return

        mismatches = set()
        for name in sorted(c_api):
            value, line_number = c_api[name]
            if name not in table:
                self.add(
                    C_API_REL,
                    line_number,
                    "error",
                    "error-codes",
                    "%s is defined in c_api.h but missing from the error "
                    "table in docs/c-api.md" % name,
                )
                continue
            table_value, table_line = table[name]
            if table_value != value:
                self.add(
                    DOC_C_API_REL,
                    table_line,
                    "error",
                    "error-codes",
                    "%s is %d in c_api.h but the table says %d"
                    % (name, value, table_value),
                )
                mismatches.add(name)

        mapped = {}
        for name in sorted(types):
            value, line_number = types[name]
            if name == "Ok":
                continue
            candidates = cxx_abi_candidates(name)
            chosen = candidates[0]
            for candidate in candidates:
                if candidate in table or candidate in c_api:
                    chosen = candidate
                    break
            mapped[chosen] = name
            if chosen not in table:
                if chosen not in c_api:
                    self.add(
                        TYPES_REL,
                        line_number,
                        "error",
                        "error-codes",
                        "%s is defined in types.h (as %s) but missing from "
                        "the error table in docs/c-api.md" % (name, chosen),
                    )
                continue
            table_value, table_line = table[chosen]
            if table_value != value and chosen not in mismatches:
                self.add(
                    DOC_C_API_REL,
                    table_line,
                    "error",
                    "error-codes",
                    "%s is %d in types.h (%s, line %d) but the table says %d"
                    % (chosen, value, name, line_number, table_value),
                )
                mismatches.add(chosen)

        for name in sorted(table):
            if name in c_api or name in mapped:
                continue
            _, table_line = table[name]
            self.add(
                DOC_C_API_REL,
                table_line,
                "error",
                "error-codes",
                "%s is listed in the error table but no header defines it"
                % name,
            )

    def check_binding_mentions(self, c_api):
        targets = (
            ("bindings/dotnet/Nodestone.Sdk/ErrorCode.cs", "dotnet"),
            ("bindings/java/src/main/java/io/nodestone/sdk/ErrorCode.java", "java"),
        )
        for rel_path, style in targets:
            lines = self.get_lines(self.root / rel_path)
            if lines is None:
                self.add(
                    rel_path,
                    1,
                    "warn",
                    "error-codes",
                    "binding enum file is missing; cannot check error-code "
                    "coverage",
                )
                continue
            text = "\n".join(lines)
            declaration_line = 1
            for number, line in enumerate(lines, 1):
                if re.search(r"\benum\s+ErrorCode\b", line):
                    declaration_line = number
                    break
            for name in sorted(c_api):
                suffix = name[len("NS_ERROR_"):]
                if style == "dotnet":
                    expected = snake_to_pascal(suffix)
                else:
                    expected = suffix
                if re.search(r"\b" + re.escape(expected) + r"\b", text):
                    continue
                self.add(
                    rel_path,
                    declaration_line,
                    "warn",
                    "error-codes",
                    "does not mention %s (expected %s in the binding enum)"
                    % (name, expected),
                )

    # -- 7. version-literal -------------------------------------------------

    def check_version_literals(self):
        for rel_path in sorted(self.docs):
            base = rel_path.rsplit("/", 1)[-1].upper()
            if rel_path == "docs/release-playbook.md":
                continue
            if base.startswith("CHANGELOG"):
                continue
            path = self.docs[rel_path]
            lines = self.get_lines(path)
            if lines is None:
                continue
            mask, _ = self.fence_info(path, lines)
            for index, line in enumerate(lines):
                if mask[index]:
                    continue
                if VERSION_CLAIM_RE.search(line) is None:
                    continue
                for match in VERSION_RE.finditer(line):
                    start, end = match.start(), match.end()
                    if version_inside_longer_number(line, start, end):
                        continue
                    if version_inside_sha_token(line, start, end):
                        continue
                    self.add(
                        rel_path,
                        index + 1,
                        "warn",
                        "version-literal",
                        "bare version literal %r; use '<SDK 版本>' instead"
                        % match.group(0),
                    )

    # -- 8. footer ----------------------------------------------------------

    def check_footers(self):
        for pattern in FOOTER_REQUIRED:
            if has_glob(pattern):
                for rel_path in sorted(self.docs):
                    if glob_matches(rel_path, pattern):
                        self.check_footer_file(rel_path)
                continue
            path = self.root / pattern
            if not path.is_file():
                self.add(
                    pattern,
                    1,
                    "error",
                    "footer",
                    "required document is missing (footer required)",
                )
                continue
            self.check_footer_file(pattern)

    def check_footer_file(self, rel_path):
        lines = self.get_lines(self.root / rel_path)
        if lines is None:
            self.add(
                rel_path,
                1,
                "error",
                "footer",
                "document could not be read (footer required)",
            )
            return
        content = [
            (number, line)
            for number, line in enumerate(lines, 1)
            if line.strip()
        ]
        if not content:
            self.add(
                rel_path,
                1,
                "warn",
                "footer",
                "document is empty; missing footer line: " + FOOTER_EXAMPLE,
            )
            return
        number, last_line = content[-1]
        if not FOOTER_RE.fullmatch(last_line.rstrip()):
            self.add(
                rel_path,
                number,
                "warn",
                "footer",
                "missing or malformed footer; expected: " + FOOTER_EXAMPLE,
            )


def configure_stdout():
    """Make UTF-8 output safe on consoles with a legacy code page."""
    for stream in (sys.stdout, sys.stderr):
        reconfigure = getattr(stream, "reconfigure", None)
        if reconfigure is None:
            continue
        try:
            reconfigure(encoding="utf-8", errors="replace")
        except (OSError, ValueError):
            pass


def print_listing():
    print("docs-lint rules:")
    for rule, level, description in RULES:
        print("  %s: %s - %s" % (rule, level, description))
    print("")
    print("line budgets:")
    for pattern, budget in LINE_BUDGETS.items():
        print("  %4d  %s" % (budget, pattern))


def main(argv=None):
    configure_stdout()
    parser = argparse.ArgumentParser(
        prog="docs-lint.py",
        description="Lint the NodeStone Markdown documentation.",
    )
    parser.add_argument(
        "--strict",
        action="store_true",
        help="treat warnings as failures",
    )
    parser.add_argument(
        "--root",
        default=None,
        metavar="PATH",
        help="repository root (default: two levels above this script)",
    )
    parser.add_argument(
        "--only",
        action="append",
        choices=RULE_IDS,
        metavar="RULE",
        help="run only this rule (repeatable)",
    )
    parser.add_argument(
        "--list",
        action="store_true",
        help="list rule ids and the line budget table, then exit",
    )
    args = parser.parse_args(argv)

    if args.list:
        print_listing()
        return 0

    if args.root:
        root = Path(args.root)
    else:
        root = Path(__file__).resolve().parents[1]
    try:
        root = root.resolve()
    except (OSError, RuntimeError):
        parser.error("cannot resolve root: %s" % args.root)
    if not root.is_dir():
        parser.error("root is not a directory: %s" % root)

    linter = Linter(root, args.only)
    findings = linter.run()
    for rel_path, line_number, level, rule, message in findings:
        print("%s:%d: %s: %s: %s" % (rel_path, line_number, level, rule, message))
    errors = sum(1 for finding in findings if finding[2] == "error")
    warnings = len(findings) - errors
    files = len({finding[0] for finding in findings})
    print(
        "%d error(s), %d warning(s) in %d file(s)"
        % (errors, warnings, files)
    )
    if errors or (args.strict and warnings):
        return 1
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
