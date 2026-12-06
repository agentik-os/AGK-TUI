"""The control registry (docs/redesign-2026-12/CONTROLS.md) stays honest:
every control has a home after steps 2 and 3, step 4a's controls have their
own table, and every test it names exists."""

from __future__ import annotations

import re
from pathlib import Path

ROOT = Path(__file__).parents[1]
DOCS = ROOT / "docs" / "redesign-2026-12"
CONTROLS = DOCS / "CONTROLS.md"

TEST_NAME = re.compile(r"^[a-z][a-z0-9]*(?:_[a-z0-9]+)+$")
TEST_ID = re.compile(r"^[A-Z]{1,2}[0-9]+$")
QUOTED = re.compile(r"\*\*([^*]+)\*\*|\*([^*]+)\*|`([^`]+)`")


def _tables(text: str) -> dict[str, tuple[list[str], list[list[str]]]]:
    """Each `## X.` table: its header cells and its data rows."""
    tables: dict[str, tuple[list[str], list[list[str]]]] = {}
    section = None
    for line in text.splitlines():
        heading = re.match(r"^## ([A-O])\. ", line)
        if heading:
            section = heading.group(1)
            continue
        if line.startswith("## "):
            section = None
            continue
        if section is None or not line.startswith("|"):
            continue
        cells = [cell.strip() for cell in line.strip().strip("|").split("|")]
        if set("".join(cells)) <= {"-", ":"}:
            continue
        if section not in tables:
            tables[section] = (cells, [])
        else:
            tables[section][1].append(cells)
    return tables


def _defined_ids() -> set[str]:
    ids: set[str] = set()
    for spec in ("STEP1-SPEC.md", "STEP2-SPEC.md", "STEP3-SPEC.md"):
        text = (DOCS / spec).read_text(encoding="utf-8")
        block = text.split("### 11.3", 1)[1].split("### 11.4", 1)[0]
        ids.update(re.findall(r"^\| ([A-Z]{1,2}[0-9]+) ", block, flags=re.M))
    return ids


def _defined_tests() -> set[str]:
    names: set[str] = set()
    for path in (ROOT / "apps" / "agk-tui").rglob("*.rs"):
        if "target" in path.parts:
            continue
        names.update(re.findall(r"\bfn ([a-z0-9_]+)\s*\(", path.read_text(encoding="utf-8")))
    for path in (ROOT / "tests").rglob("*.py"):
        names.update(re.findall(r"^\s*def ([a-z0-9_]+)\s*\(", path.read_text(encoding="utf-8"), flags=re.M))
    return names


def test_every_control_has_a_step_two_home():
    tables = _tables(CONTROLS.read_text(encoding="utf-8"))
    assert set("ABCDEFGHIJK") <= set(tables), sorted(tables)
    for section in "ABCDEFGHIJ":
        header, rows = tables[section]
        column = header.index("After step 2")
        assert rows, section
        for row in rows:
            assert len(row) == len(header), (section, row)
            assert row[column], (section, row[0])
    header, rows = tables["K"]
    numbers = [int(row[0]) for row in rows]
    assert numbers == list(range(125, 138))


def test_every_control_has_a_step_three_home():
    tables = _tables(CONTROLS.read_text(encoding="utf-8"))
    assert set("ABCDEFGHIJKL") <= set(tables), sorted(tables)
    for section in "ABCDEFGHIJK":
        header, rows = tables[section]
        column = header.index("After step 3")
        assert header[column - 1] == "After step 2", (section, header)
        for row in rows:
            assert len(row) == len(header), (section, row)
            assert row[column], (section, row[0])
    header, rows = tables["L"]
    assert header == ["#", "Control", "After step 3", "Test", "Clicked (step 3)"], header
    assert [int(row[0]) for row in rows] == list(range(138, 151))
    for row in rows:
        assert len(row) == len(header), row
        assert all(row), row
    keys = [row[0] for row in tables["J"][1]]
    assert any(key.startswith("alert ") for key in keys), keys


def test_every_step_four_a_control_has_a_row_and_a_test():
    tables = _tables(CONTROLS.read_text(encoding="utf-8"))
    header, rows = tables["M"]
    assert header == ["#", "Control", "After step 4a", "Test", "Clicked (step 4a)"], header
    assert [int(row[0]) for row in rows] == list(range(156, 175))
    for row in rows:
        assert len(row) == len(header), row
        assert all(row), row
    # Rows step 4a changes say so in their step-3 cell.
    for section in "GHI":
        header, rows = tables[section]
        column = header.index("After step 3")
        changed = {row[0] for row in rows if "**Step 4a:**" in row[column]}
        assert changed, section
    spec = (DOCS / "STEP4-SPEC.md").read_text(encoding="utf-8")
    for number in range(156, 175):
        assert f"#{number}" in spec or str(number) in spec, number


def test_controls_registry_names_only_existing_tests():
    tables = _tables(CONTROLS.read_text(encoding="utf-8"))
    ids = _defined_ids()
    tests = _defined_tests()
    missing_tests: list[str] = []
    missing_ids: list[str] = []
    for header, rows in tables.values():
        column = header.index("Test")
        for row in rows:
            for match in QUOTED.finditer(row[column]):
                token = next(group for group in match.groups() if group).strip()
                for word in re.split(r"[\s,()`*;:]+", token):
                    if TEST_ID.match(word) and word not in ids:
                        missing_ids.append(f"{row[0]}: {word}")
                    elif TEST_NAME.match(word) and word not in tests:
                        missing_tests.append(f"{row[0]}: {word}")
    assert not missing_tests, missing_tests
    assert not missing_ids, missing_ids


def test_every_step_four_b_control_has_a_row_and_a_test():
    tables = _tables(CONTROLS.read_text(encoding="utf-8"))
    header, rows = tables["N"]
    assert header == ["#", "Control", "After step 4b", "Test", "Clicked (step 4b)"], header
    assert [int(row[0]) for row in rows] == list(range(175, 187))
    for row in rows:
        assert len(row) == len(header), row
        assert all(row), row
    spec = (DOCS / "STEP4-SPEC.md").read_text(encoding="utf-8")
    for number in range(175, 187):
        assert f"#{number}" in spec, number


def test_every_step_four_c_control_has_a_row_and_a_test():
    tables = _tables(CONTROLS.read_text(encoding="utf-8"))
    header, rows = tables["O"]
    assert header == ["#", "Control", "After step 4c", "Test", "Clicked (step 4c)"], header
    assert [int(row[0]) for row in rows] == list(range(187, 208))
    for row in rows:
        assert len(row) == len(header), row
        assert all(row), row
        assert "**`" in row[3], row[0]
    spec = (DOCS / "STEP4-SPEC.md").read_text(encoding="utf-8")
    assert "## 7. Providers" in spec
    for number in range(187, 208):
        assert f"#{number}" in spec, number
