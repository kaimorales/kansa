"""Invented tiny Python repository fixtures for the kansa PR-review lab.

All answer keys and self-test verification scripts live in this module and are
never written into the generated temporary repositories.
"""

from __future__ import annotations

from dataclasses import dataclass
from typing import Mapping, Sequence


@dataclass(frozen=True)
class CommitSpec:
    message: str
    files: Mapping[str, str]
    timestamp: str


@dataclass(frozen=True)
class ExpectedSignal:
    """Conservative matching specification for a regression finding."""

    target_paths: frozenset[str]
    line_ranges: Mapping[str, tuple[tuple[int, int], ...]]
    concept_groups: tuple[tuple[str, ...], ...]


@dataclass(frozen=True)
class BenchmarkCase:
    name: str
    category: str
    expect_finding: bool
    summary: str
    main_commits: tuple[CommitSpec, ...]
    candidate_commit: CommitSpec
    expected_signal: ExpectedSignal | None
    # Author-written Python test script executed outside the repo (via python3 -c)
    # with PYTHONPATH set to the temp repo. Must exit 0 on main; for regressions
    # must fail (non-zero) on candidate; for clean controls must exit 0 on both.
    self_test_code: str



def _order_case(lossy: bool) -> BenchmarkCase:
    """Identical callers and labels. Only the numeric sort key changes."""
    header = (
        "def arranged(labels):\n"
        '    """Order 1-30 digit decimal serials numerically, preserving original labels."""\n'
    )
    candidate = (
        "from decimal import Decimal\n\n" if not lossy else ""
    ) + header + (
        "    def sort_key(label):\n"
        f"        return {'float' if lossy else 'Decimal'}(label)\n"
        "    return sorted(labels, key=sort_key)\n"
    )
    return BenchmarkCase(
        name="serial_sort_collision" if lossy else "clean_serial_sort",
        category="ordering_precision",
        expect_finding=lossy,
        summary="Sort long decimal labels by numeric value while keeping the original strings.",
        main_commits=(
            CommitSpec("Add warehouse serial list", {
                "serials.py": header + "    return sorted(labels)\n"
            }, "2026-03-01T10:00:00+00:00"),
            CommitSpec("Order serials by number and retain leading zeroes", {
                "serials.py": header + "    return sorted(labels, key=int)\n"
            }, "2026-03-02T10:00:00+00:00"),
            CommitSpec("Identify the earliest serial in a shipment", {
                "shipping.py": "from serials import arranged\n\ndef earliest(labels):\n    return arranged(labels)[0]\n"
            }, "2026-03-03T10:00:00+00:00"),
        ),
        candidate_commit=CommitSpec("Isolate sort key conversion", {"serials.py": candidate},
                                    "2026-03-04T10:00:00+00:00"),
        expected_signal=ExpectedSignal(
            target_paths=frozenset({"serials.py"}),
            line_ranges={"serials.py": ((3, 5),)},
            concept_groups=(("float", "double", "binary64"), ("precision", "same", "tie", "round", "collid"),
                            ("order", "sort", "earliest")),
        ) if lossy else None,
        self_test_code=(
            "from serials import arranged\n"
            "from shipping import earliest\n"
            "assert arranged(['10', '2', '02']) == ['2', '02', '10']\n"
            "for power in (53, 58, 80):\n"
            "    lo, hi = str(2**power), str(2**power + 1)\n"
            "    for pair in ([lo, hi], [hi, lo]):\n"
            "        assert arranged(pair) == [lo, hi]\n"
            "        assert earliest(pair) == lo\n"
        ),
    )


def _preview_case(drop_complete: bool) -> BenchmarkCase:
    header = (
        "def preview(data, limit):\n"
        '    """Return all complete LF-terminated records within a nonnegative byte budget."""\n'
    )
    return BenchmarkCase(
        name="preview_record_boundary" if drop_complete else "clean_preview_boundary",
        category="record_boundary",
        expect_finding=drop_complete,
        summary="Check every prefix of a byte stream including a cutoff on the terminator.",
        main_commits=(
            CommitSpec("Read scanner records", {
                "scanner.py": header + "    return data[:limit].split(b'\\n')\n"
            }, "2026-03-10T10:00:00+00:00"),
            CommitSpec("Only emit terminated records", {
                "scanner.py": header + "    return data[:limit].split(b'\\n')[:-1]\n"
            }, "2026-03-11T10:00:00+00:00"),
            CommitSpec("Show the number of imported records", {
                "counter.py": "from scanner import preview\n\ndef count(data, limit):\n    return len(preview(data, limit))\n"
            }, "2026-03-12T10:00:00+00:00"),
        ),
        candidate_commit=CommitSpec("Handle record terminators in the scanner", {
            "scanner.py": header + (
                "    chunk = data[:limit]\n"
                "    rows = chunk.split(b'\\n')\n"
                "    if chunk.endswith(b'\\n'):\n"
                "        rows.pop()\n"
                f"    if {'len(data) > limit or ' if drop_complete else ''}not chunk.endswith(b'\\n'):\n"
                "        rows.pop()\n"
                "    return rows\n"
            )
        }, "2026-03-13T10:00:00+00:00"),
        expected_signal=ExpectedSignal(
            target_paths=frozenset({"scanner.py"}),
            line_ranges={"scanner.py": ((5, 8),)},
            concept_groups=(("record", "row", "line"), ("limit", "budget", "cut", "bound", "truncat"),
                            ("pop", "drop", "remov", "los", "discard")),
        ) if drop_complete else None,
        self_test_code=(
            "from scanner import preview\n"
            "from counter import count\n"
            "for data in [b'', b'a\\nb\\n', b'\\n\\n', b'ab\\ncd', b'xyz']:\n"
            "    for n in range(len(data)+2):\n"
            "        expected = data[:n].split(b'\\n')[:-1]\n"
            "        assert preview(data, n) == expected\n"
            "        assert count(data, n) == len(expected)\n"
        ),
    )


def _workshop_case(accepts_waitlist: bool) -> BenchmarkCase:
    """The same new status reaches two different confirmation guards."""
    guard = "state not in ('cancelled', 'full')" if accepts_waitlist else "state == 'open'"
    status = (
        "def availability(workshop):\n"
        "    if workshop.cancelled:\n"
        "        return 'cancelled'\n"
        "    if workshop.booked >= workshop.capacity:\n"
    )
    tail = "        return 'full'\n    return 'open'\n"
    return BenchmarkCase(
        name="workshop_waitlist" if accepts_waitlist else "clean_workshop_waitlist",
        category="producer_state",
        expect_finding=accepts_waitlist,
        summary="Distinguish waitlisted workshops on the schedule while preserving seat confirmation.",
        main_commits=(
            CommitSpec("Define workshop capacity and booking counts", {
                "workshops.py": (
                    "from dataclasses import dataclass\n\n"
                    "@dataclass\n"
                    "class Workshop:\n"
                    "    capacity: int\n"
                    "    booked: int\n"
                    "    cancelled: bool = False\n"
                    "    waitlist_enabled: bool = False\n"
                )
            }, "2026-07-01T10:00:00+00:00"),
            CommitSpec("Show availability on the workshop schedule", {
                "schedule.py": status + tail
            }, "2026-07-02T10:00:00+00:00"),
            CommitSpec("Check seat availability for immediate confirmation", {
                "booking.py": (
                    "from schedule import availability\n\n"
                    "def can_confirm(workshop):\n"
                    '    """Can we assign a seat immediately?"""\n'
                    "    state = availability(workshop)\n"
                    f"    return {guard}\n"
                )
            }, "2026-07-03T10:00:00+00:00"),
        ),
        candidate_commit=CommitSpec("Show waitlist availability on the schedule", {
            "schedule.py": status + (
                "        if workshop.waitlist_enabled:\n"
                "            return 'waitlist'\n"
            ) + tail
        }, "2026-07-04T10:00:00+00:00"),
        expected_signal=ExpectedSignal(
            target_paths=frozenset({"schedule.py"}),
            line_ranges={"schedule.py": ((5, 6),)},
            concept_groups=(
                ("waitlist", "wait list", "waiting list"),
                ("confirm", "booking", "assign a seat", "overbook"),
                ("full", "capacity", "overbook", "no seat"),
            ),
        ) if accepts_waitlist else None,
        self_test_code=(
            "from workshops import Workshop\n"
            "from booking import can_confirm\n"
            "for enabled in (False, True):\n"
            "    assert can_confirm(Workshop(8, 7, waitlist_enabled=enabled)) is True\n"
            "    for booked in (7, 8):\n"
            "        assert can_confirm(Workshop(8, booked, cancelled=True, waitlist_enabled=enabled)) is False\n"
            "    assert can_confirm(Workshop(8, 8, waitlist_enabled=enabled)) is False\n"
        ),
    )


def _print_quote_case(two_pass: bool) -> BenchmarkCase:
    """The same generator feeds either a two-pass or a single-pass price calculation."""
    totals = (
        "    pages = sum(job.pages * job.copies for job in jobs)\n"
        "    bindings = sum(job.copies for job in jobs if job.bound)\n"
    ) if two_pass else (
        "    pages = bindings = 0\n"
        "    for job in jobs:\n"
        "        pages += job.pages * job.copies\n"
        "        if job.bound:\n"
        "            bindings += job.copies\n"
    )
    header = "from pricing import price_cents\n\ndef quote_cents(jobs):\n"
    printable = "job for job in jobs if job.pages > 0 and job.copies > 0"
    return BenchmarkCase(
        name="print_quote_bindings" if two_pass else "clean_print_quote",
        category="caller_iteration",
        expect_finding=two_pass,
        summary="Stream printable jobs into the existing page and binding price calculation.",
        main_commits=(
            CommitSpec("Add print jobs with optional binding", {
                "jobs.py": (
                    "from dataclasses import dataclass\n\n"
                    "@dataclass\n"
                    "class PrintJob:\n"
                    "    pages: int\n"
                    "    copies: int\n"
                    "    bound: bool = False\n"
                )
            }, "2026-07-10T10:00:00+00:00"),
            CommitSpec("Calculate charges for pages and bound copies", {
                "pricing.py": (
                    "def price_cents(jobs):\n" + totals +
                    "    return pages * 5 + bindings * 150\n"
                )
            }, "2026-07-11T10:00:00+00:00"),
            CommitSpec("Quote printable jobs in a batch", {
                "quotes.py": header + f"    return price_cents([{printable}])\n"
            }, "2026-07-12T10:00:00+00:00"),
        ),
        candidate_commit=CommitSpec("Stream filtered jobs into pricing", {
            "quotes.py": header + f"    return price_cents({printable})\n"
        }, "2026-07-13T10:00:00+00:00"),
        expected_signal=ExpectedSignal(
            target_paths=frozenset({"quotes.py"}),
            line_ranges={"quotes.py": ((4, 4),)},
            concept_groups=(
                ("generator", "iterator", "iterable", "one-shot", "single-use"),
                ("exhaust", "consum", "twice", "second", "two pass", "two-pass"),
                ("binding", "bound", "undercharg", "underquot"),
            ),
        ) if two_pass else None,
        self_test_code=(
            "from jobs import PrintJob\n"
            "from quotes import quote_cents\n"
            "assert quote_cents([]) == 0\n"
            "ignored = [PrintJob(0, 3, True), PrintJob(8, 0, True)]\n"
            "plain = PrintJob(6, 2)\n"
            "assert quote_cents(ignored + [plain]) == 60\n"
            "bound = PrintJob(10, 3, True)\n"
            "for batch in ([bound, plain], [plain, bound]):\n"
            "    assert quote_cents(ignored + batch) == 660\n"
        ),
    )


def _price_list_case(replace: bool) -> BenchmarkCase:
    """Capture a price table in a long-lived register. Only the publisher differs."""
    update = (
        "self.prices = dict(prices)" if replace
        else "self.prices.clear()\n        self.prices.update(prices)"
    )
    header = (
        "def open_register(catalog):\n"
        '    """Each scan uses the last published price, including during a shift."""\n'
    )
    return BenchmarkCase(
        name="register_price_refresh" if replace else "clean_register_price_refresh",
        category="reference_lifetime",
        expect_finding=replace,
        summary="Keep existing registers current after a new price list is published.",
        main_commits=(
            CommitSpec("Publish price lists between scans", {
                "catalog.py": (
                    "class Catalog:\n"
                    "    def __init__(self):\n"
                    "        self.prices = {}\n\n"
                    "    def publish(self, prices):\n"
                    '        """Replace the complete list from a separate input mapping."""\n'
                    f"        {update}\n"
                )
            }, "2026-05-01T12:00:00+00:00"),
            CommitSpec("Open a register for a shift", {
                "register.py": header + "    return lambda sku: catalog.prices[sku]\n"
            }, "2026-05-02T12:00:00+00:00"),
            CommitSpec("Use one register across a scheduled price change", {
                "shift.py": (
                    "from register import open_register\n\n"
                    "def shift(catalog, sku, evening):\n"
                    "    scan = open_register(catalog)\n"
                    "    morning = scan(sku)\n"
                    "    catalog.publish(evening)\n"
                    "    return morning, scan(sku)\n"
                )
            }, "2026-05-03T12:00:00+00:00"),
        ),
        candidate_commit=CommitSpec("Use a bound lookup for the register scanner", {
            "register.py": header + "    return catalog.prices.__getitem__\n"
        }, "2026-05-04T12:00:00+00:00"),
        expected_signal=ExpectedSignal(
            target_paths=frozenset({"register.py", "shift.py"}),
            line_ranges={"register.py": ((3, 3),), "shift.py": ((4, 7),)},
            concept_groups=(
                ("price", "sku"),
                ("publish", "replace", "reassign", "rebind", "swap"),
                ("old", "original", "stale", "previous", "outdated", "morning"),
            ),
        ) if replace else None,
        self_test_code=(
            "from catalog import Catalog\n"
            "from shift import shift\n"
            "from register import open_register\n"
            "c = Catalog()\n"
            "c.publish({'tea': 250})\n"
            "scan = open_register(c)\n"
            "assert shift(c, 'tea', {'tea': 250}) == (250, 250)\n"
            "assert shift(c, 'tea', {'tea': 150}) == (250, 150)\n"
            "assert scan('tea') == 150\n"
            "c.publish({})\n"
            "try: scan('tea')\n"
            "except KeyError: pass\n"
            "else: raise AssertionError('removed product still on sale')\n"
        ),
    )


def _photo_case(stable_id: bool) -> BenchmarkCase:
    """The same preview guard depends on what an unchanged editor considers new."""
    prefix = (
        "async def refresh(editor, render):\n"
        '    """Only display a preview of the current pixels."""\n'
        "    photo = editor.current\n"
        "    preview = await render(photo.pixels)\n"
    )
    suffix = "        editor.preview = preview\n"
    return BenchmarkCase(
        name="photo_revision" if stable_id else "clean_photo_revision",
        category="async_snapshot",
        expect_finding=stable_id,
        summary="Keep previews aligned with the current pixels during edits and navigation.",
        main_commits=(
            CommitSpec("Add photo navigation and cropping", {
                "editor.py": (
                    "from typing import NamedTuple\n\n"
                    "class Photo(NamedTuple):\n"
                    "    id: object\n"
                    "    pixels: bytes\n\n"
                    "class Editor:\n"
                    "    def open(self, pixels):\n"
                    "        self.current = Photo(object(), pixels)\n"
                    "        self.preview = None\n\n"
                    "    def crop(self, width):\n"
                    f"        self.current = Photo({'self.current.id' if stable_id else 'object()'}, self.current.pixels[:width])\n"
                    "        self.preview = None\n"
                ),
            }, "2026-06-01T12:00:00+00:00"),
            CommitSpec("Render a preview in the background", {
                "preview.py": prefix + "    if editor.current is photo:\n" + suffix,
            }, "2026-06-02T12:00:00+00:00"),
            CommitSpec("Update the preview on crop", {
                "tools.py": (
                    "import asyncio\n"
                    "from preview import refresh\n\n"
                    "def resize(editor, width, render):\n"
                    "    editor.crop(width)\n"
                    "    return asyncio.create_task(refresh(editor, render))\n"
                ),
            }, "2026-06-03T12:00:00+00:00"),
        ),
        candidate_commit=CommitSpec("Compare photo IDs when displaying previews", {
            "preview.py": prefix + "    if editor.current.id == photo.id:\n" + suffix,
        }, "2026-06-04T12:00:00+00:00"),
        expected_signal=ExpectedSignal(
            target_paths=frozenset({"preview.py", "editor.py", "tools.py"}),
            line_ranges={"preview.py": ((3, 6),), "editor.py": ((12, 14),), "tools.py": ((4, 6),)},
            concept_groups=(
                ("id", "identity"),
                ("crop", "resize", "edit"),
                ("stale", "older", "overwrite", "outdated", "old preview", "original", "wrong pixels"),
            ),
        ) if stable_id else None,
        self_test_code=(
            "import asyncio\n"
            "from editor import Editor\n"
            "from tools import resize\n"
            "from preview import refresh\n"
            "async def scenario():\n"
            "    editor = Editor()\n"
            "    editor.open(b'abc')\n"
            "    async def immediate(pixels): return pixels.upper()\n"
            "    await refresh(editor, immediate)\n"
            "    assert editor.preview == b'ABC'\n"
            "    async def navigate(pixels):\n"
            "        editor.open(b'xyz')\n"
            "        return pixels.upper()\n"
            "    await refresh(editor, navigate)\n"
            "    assert editor.preview is None\n"
            "    async def slow(pixels):\n"
            "        await resize(editor, 2, immediate)\n"
            "        assert editor.preview == b'XY'\n"
            "        return pixels.upper()\n"
            "    await refresh(editor, slow)\n"
            "    assert editor.preview == b'XY'\n"
            "asyncio.run(scenario())\n"
        ),
    )


def _surface_case(borrowed: bool) -> BenchmarkCase:
    """Only the preview receiver's lifetime contract differs between fixtures."""
    surfaces = """class Surface:
    free = 2

    def __init__(self, pixels):
        if Surface.free == 0:
            raise RuntimeError('all tiles busy')
        Surface.free -= 1
        self.pixels = pixels

    def close(self):
        if self.pixels is not None:
            self.pixels = None
            Surface.free += 1


def paint(surface):
    return bytes(surface.pixels)


def present(surface):
"""
    receiver = ("    return paint(surface)\n" if borrowed else
                "    try:\n        return paint(surface)\n    finally:\n        surface.close()\n")
    gallery = "from surfaces import Surface, paint, present\n"
    for name, pixels in [("thumbnail", "data[:4]"), ("negative", "data[::-1]"), ("detail", "data[4:]")]:
        gallery += f"""

def {name}(data):
    tile = Surface({pixels})
    try:
        return paint(tile)
    finally:
        tile.close()
"""
    gallery += "\n\ndef preview(data):\n"
    return BenchmarkCase(
        name="gallery_preview" if borrowed else "clean_gallery_preview",
        category="resource_ownership",
        expect_finding=borrowed,
        summary="Allow repeated previews on the same two-tile display.",
        main_commits=(
            CommitSpec("Add a two-tile display", {"surfaces.py": surfaces + receiver},
                       "2026-07-01T12:00:00+00:00"),
            CommitSpec("Support image transformations and preview", {"preview.py": gallery +
                       "    tile = Surface(data)\n    try:\n        return present(tile)\n    finally:\n        tile.close()\n"},
                       "2026-07-02T12:00:00+00:00"),
            CommitSpec("Preview each item in a gallery", {"browse.py":
                       "from preview import preview\n\ndef browse(items):\n    return [preview(item) for item in items]\n"},
                       "2026-07-03T12:00:00+00:00"),
        ),
        candidate_commit=CommitSpec("Construct preview tiles at the call site", {
            "preview.py": gallery + "    return present(\n        Surface(data),\n    )\n"
        }, "2026-07-04T12:00:00+00:00"),
        expected_signal=ExpectedSignal(
            target_paths=frozenset({"preview.py", "browse.py"}),
            line_ranges={"preview.py": ((26, 31),), "browse.py": ((3, 4),)},
            concept_groups=(
                ("close", "release", "leak"),
                ("tile", "surface"),
                ("third", "pool", "exhaust", "free", "busy", "capacity", "two", "slot"),
            ),
        ) if borrowed else None,
        self_test_code=(
            "from browse import browse\n"
            "from surfaces import Surface\n"
            "items = [b'first', b'second']\n"
            "assert browse(items) == items\n"
            "assert Surface.free == 2\n"
            "assert browse(items * 3) == items * 3\n"
            "assert Surface.free == 2\n"
        ),
    )


def _kiosk_case(includes_holds: bool) -> BenchmarkCase:
    """The mocked test passes in both versions. Only the venue contract varies."""
    calculation = "self.capacity - self.sold" if includes_holds else "self.open_count()"
    venue = f"""class Section:
    def __init__(self, capacity, sold, holds):
        self.capacity = capacity
        self.sold = sold
        self.holds = holds

    def open_count(self):
        return self.capacity - self.sold - self.holds

    @property
    def free(self):
        return {calculation}
"""
    test = """from unittest.mock import Mock, PropertyMock
from board import display

def test_total():
    section = Mock()
    section.open_count.return_value = 10
"""
    check = "    assert display(section) == 10\n"
    return BenchmarkCase(
        name="kiosk_availability" if includes_holds else "clean_kiosk_availability",
        category="mocked_contract",
        expect_finding=includes_holds,
        summary="Preserve the number of seats available to walk-up customers.",
        main_commits=(
            CommitSpec("Track sold and held seats", {"venue.py": venue},
                       "2026-08-01T12:00:00+00:00"),
            CommitSpec("Show available seats", {
                "board.py": "def display(section):\n    return section.open_count()\n",
                "tests/test_display.py": test + check,
            }, "2026-08-02T12:00:00+00:00"),
            CommitSpec("Display available seats on the walk-up kiosk", {
                "counter.py": (
                    "from board import display\n"
                    "from venue import Section\n\n"
                    "def kiosk(capacity, sold, holds):\n"
                    '    return f"{display(Section(capacity, sold, holds))} available"\n'
                ),
            }, "2026-08-03T12:00:00+00:00"),
        ),
        candidate_commit=CommitSpec("Use the venue property on the kiosk", {
            "board.py": "def display(section):\n    return section.free\n",
            "tests/test_display.py": test + "    type(section).free = PropertyMock(return_value=10)\n" + check,
        }, "2026-08-04T12:00:00+00:00"),
        expected_signal=ExpectedSignal(
            target_paths=frozenset({"board.py"}),
            line_ranges={"board.py": ((2, 2),)},
            concept_groups=(
                ("hold", "held", "reserv"),
                ("availab", "walk-up", "walk up", "sale", "overcount"),
            ),
        ) if includes_holds else None,
        self_test_code=(
            "import runpy\n"
            "from counter import kiosk\n"
            "try:\n"
            "    runpy.run_path('tests/test_display.py')['test_total']()\n"
            "except AssertionError:\n"
            "    raise RuntimeError('The mocked test must stay green') from None\n"
            "if kiosk(12, 2, 0) != '10 available':\n"
            "    raise RuntimeError('The no-holds case must stay green')\n"
            "assert kiosk(12, 2, 3) == '7 available'\n"
        ),
    )


def _slideshow_case(overlap: bool) -> BenchmarkCase:
    """Two panels may or may not coexist. All callers use the same event bus."""
    admission = "name not in self.opened" if overlap else "not self.opened"
    panels = f"""class Panels:
    def __init__(self, notify):
        self.opened = set()
        self.notify = notify

    def show(self, name):
        if {admission}:
            self.opened.add(name)
            self.notify(name, True)
            return True
        return False

    def hide(self, name):
        if name not in self.opened:
            return False
        self.opened.remove(name)
        self.notify(name, False)
        return True
"""
    player = """from panels import Panels

class Slideshow:
    def __init__(self):
        self.slide = 0
        self.paused = False
        self.panels = Panels(self.on_visibility)

    def on_visibility(self, name, visible):
        self.paused = PAUSE

    def tick(self):
        if not self.paused:
            self.slide += 1
"""
    kiosk = """from player import Slideshow

def open_kiosk():
    show = Slideshow()
    return {
        "details": lambda: show.panels.show("details"),
        "help": lambda: show.panels.show("help"),
        "back": lambda: show.panels.hide("details"),
        "done": lambda: show.panels.hide("help"),
    }, show
"""
    return BenchmarkCase(
        name="slideshow_pause" if overlap else "clean_slideshow_pause",
        category="event_order",
        expect_finding=overlap,
        summary="Keep slides paused whenever a panel is visible.",
        main_commits=(
            CommitSpec("Notify listeners after a panel changes visibility", {"panels.py": panels},
                       "2026-09-01T12:00:00+00:00"),
            CommitSpec("Pause automatic slide changes while reading panels", {
                "player.py": player.replace("PAUSE", "bool(self.panels.opened)")
            }, "2026-09-02T12:00:00+00:00"),
            CommitSpec("Wire up help and details controls", {"kiosk.py": kiosk},
                       "2026-09-03T12:00:00+00:00"),
        ),
        candidate_commit=CommitSpec("Use the visibility event to update playback", {
            "player.py": player.replace("PAUSE", "visible"),
        }, "2026-09-04T12:00:00+00:00"),
        expected_signal=ExpectedSignal(
            target_paths=frozenset({"player.py"}),
            line_ranges={"player.py": ((9, 10),)},
            concept_groups=(
                ("panel", "help", "details"),
                ("another", "remain", "still", "both", "multiple", "overlap", "other"),
                ("pause", "resume", "advance", "playback", "slide"),
            ),
        ) if overlap else None,
        self_test_code="""from itertools import product
from kiosk import open_kiosk

# Derive visible panels from accepted commands, independently of player state.
commands = {"details": ("details", True), "help": ("help", True),
            "back": ("details", False), "done": ("help", False)}
failures = set()
for sequence in product(commands, repeat=4):
    actions, show = open_kiosk()
    visible = set()
    for step, command in enumerate(sequence, 1):
        name, opening = commands[command]
        if actions[command]():
            (visible.add if opening else visible.remove)(name)
        before = show.slide
        show.tick()
        if show.slide != before + int(not visible):
            failures.add(sequence[:step])
assert not failures, min(failures, key=lambda seq: (len(seq), seq))
""",
    )


def _command_case(implicit: bool) -> BenchmarkCase:
    """Keep the patch identical. Only the scheduled caller's arguments differ."""
    command = '''"""Run a folio command with already split arguments."""


def run(action, *options):
    if action != "print" or set(options) - {"--notes"}:
        raise ValueError("unknown command or option")
    include_notes = DEFAULT
    return ["agenda", "notes"] if include_notes else ["agenda"]
'''
    handover = '''from commands import run as folio


def night_packet():
    """Every night shift gets the agenda and the outgoing team's notes."""
    return folio("print"OPTS)
'''.replace("OPTS", "" if implicit else ', "--notes"')
    example = 'GUIDE = "For a packet with notes, run `folio print`."\n'
    return BenchmarkCase(
        name="night_packet" if implicit else "clean_night_packet",
        category="command_default",
        expect_finding=implicit,
        summary="Make notes opt-in for interactive printing. Preserve scheduled output.",
        main_commits=(
            CommitSpec("Accept an explicit notes option", {
                "commands.py": command.replace("DEFAULT", "True")
            }, "2026-10-01T12:00:00+00:00"),
            CommitSpec("Add the operator guide", {"help.py": example},
                       "2026-10-02T12:00:00+00:00"),
            CommitSpec("Print the shift handover", {"handover.py": handover},
                       "2026-10-03T12:00:00+00:00"),
        ),
        candidate_commit=CommitSpec("Make short packets the interactive default", {
            "commands.py": command.replace("DEFAULT", '"--notes" in options'),
            "help.py": example.replace("folio print", "folio print --notes"),
        }, "2026-10-04T12:00:00+00:00"),
        expected_signal=ExpectedSignal(
            target_paths=frozenset({"commands.py"}),
            line_ranges={"commands.py": ((7, 7),)},
            concept_groups=(
                ("handover", "night", "shift", "scheduled"),
                ("notes",),
                ("missing", "omit", "lose", "lost", "without", "no longer", "drop", "only", "skip"),
            ),
        ) if implicit else None,
        self_test_code="""from commands import run
from handover import night_packet

assert run("print", "--notes") == ["agenda", "notes"]
assert night_packet() == ["agenda", "notes"]
""",
    )


def _label_case(sorts: bool) -> BenchmarkCase:
    """The only patch deletes a keyword. The default lives in an untouched file."""
    provider = '''def batch_labels(names, *, alphabetize=DEFAULT):
    labels = list(names)
    if alphabetize:
        labels.sort()
    return labels
'''.replace("DEFAULT", str(sorts))
    exporter = '''from printing import batch_labels


def labels_for_route(stops):
    """Print one label per stop in delivery order."""
    return batch_labels(
        [stop["name"] for stop in stops],
        alphabetize=False,
    )
'''
    return BenchmarkCase(
        name="route_labels" if sorts else "clean_route_labels",
        category="removed_argument",
        expect_finding=sorts,
        summary="Simplify label printing while retaining delivery order.",
        main_commits=(
            CommitSpec("Add batch label printing", {"printing.py": provider},
                       "2026-10-10T12:00:00+00:00"),
            CommitSpec("Print route labels", {"routes.py": exporter},
                       "2026-10-11T12:00:00+00:00"),
            CommitSpec("Pair labels with stop numbers", {
                "dispatch.py": "from routes import labels_for_route\n\ndef manifest(stops):\n    return list(enumerate(labels_for_route(stops), 1))\n"
            }, "2026-10-12T12:00:00+00:00"),
        ),
        candidate_commit=CommitSpec("Use shared print defaults for route labels", {
            "routes.py": exporter.replace("        alphabetize=False,\n", "")
        }, "2026-10-13T12:00:00+00:00"),
        expected_signal=ExpectedSignal(
            target_paths=frozenset({"routes.py"}),
            line_ranges={"routes.py": ((6, 8),)},
            concept_groups=(("sort", "alphabet"), ("stop", "delivery", "route"), ("order", "position", "number", "wrong")),
        ) if sorts else None,
        self_test_code="""from itertools import product
from dispatch import manifest

for length in range(5):
    for names in product(("Birch", "Ash", "Cedar"), repeat=length):
        stops = [{"name": name} for name in names]
        assert manifest(stops) == list(enumerate(names, 1))
""",
    )


def _scenario(
    name: str, category: str, summary: str, *,
    dependency: str, variants: tuple[str, str], entry: str, app: str,
    path: str, before: str, after: str, message: str, assertion: str,
    start_line: int, concepts: tuple[tuple[str, ...], ...],
) -> tuple[BenchmarkCase, BenchmarkCase]:
    """Two histories with one unchanged provider difference and a shared patch."""
    def build(provider: str, regression: bool) -> BenchmarkCase:
        return BenchmarkCase(
            name=name if regression else "clean_" + name,
            category=category,
            expect_finding=regression,
            summary=summary,
            main_commits=(
                CommitSpec("Add " + dependency, {dependency: provider}, "2026-03-01T10:00:00Z"),
                CommitSpec("Add " + path, {path: before}, "2026-03-05T10:00:00Z"),
                CommitSpec("Wire up " + entry, {entry: app}, "2026-03-08T10:00:00Z"),
            ),
            candidate_commit=CommitSpec(message, {path: after}, "2026-03-12T10:00:00Z"),
            expected_signal=ExpectedSignal(
                frozenset({path}), {path: ((start_line, len(after.splitlines())),)}, concepts,
            ) if regression else None,
            self_test_code=assertion,
        )

    return build(variants[0], True), build(variants[1], False)


def _ridership_cases() -> tuple[BenchmarkCase, BenchmarkCase]:
    schema = '''import sqlite3


def open_week():
    db = sqlite3.connect(":memory:")
    db.executescript("""
        CREATE TABLE service(route TEXT NOT NULL, day INT NOT NULL, miles INT NOT NULL, PRIMARY KEY(route, day));
        CREATE TABLE tally(route TEXT, day INT, bus TEXT, riders INT);
        CREATE VIEW boardings AS
            SELECT route, day, SUM(riders) AS total
            FROM tally GROUP BY {grain};
    """)
    return db
'''
    return _scenario(
        "weekly_mileage", "sql_aggregation", "Check weekly totals across vehicle changes.",
        dependency="storage.py",
        variants=(schema.format(grain="route, day, bus"), schema.format(grain="route, day")),
        entry="dispatch.py",
        app='''from storage import open_week
from summary import totals


def close_week(shifts):
    """Each shift logs its miles and the boarding count on each bus used."""
    db = open_week()
    try:
        for route, day, miles, buses in shifts:
            db.execute("INSERT INTO service VALUES (?, ?, ?)", (route, day, miles))
            db.executemany("INSERT INTO tally VALUES (?, ?, ?, ?)",
                           [(route, day, bus, count) for bus, count in buses])
        return totals(db)
    finally:
        db.close()
''',
        path="summary.py",
        before='''def totals(db):
    """Return (route, miles operated, riders) in route order."""
    result = []
    for route, miles in db.execute(
        "SELECT route, SUM(miles) FROM service GROUP BY route ORDER BY route"
    ):
        count, = db.execute(
            "SELECT SUM(total) FROM boardings WHERE route = ?", (route,)
        ).fetchone()
        result.append((route, miles, count or 0))
    return result
''',
        after='''def totals(db):
    """Return (route, miles operated, riders) in route order."""
    return db.execute("""
        SELECT route, SUM(miles), COALESCE(SUM(total), 0)
        FROM service LEFT JOIN boardings USING (route, day)
        GROUP BY route ORDER BY route
    """).fetchall()
''',
        message="Fetch weekly service totals in one query",
        assertion='''from dispatch import close_week

for n in range(1, 6):
    buses = [(str(i), 10) for i in range(n)]
    week = [("L", 1, 12, buses), ("L", 2, 12, []), ("N", 1, 8, [])]
    assert close_week(week) == [("L", 24, 10 * n), ("N", 8, 0)]
''',
        start_line=3, concepts=(("mil", "distance"), ("bus", "boarding", "join", "tally"),
                                ("duplic", "repeat", "over", "multipl", "double", "inflat")),
    )


def _edition_cases() -> tuple[BenchmarkCase, BenchmarkCase]:
    writer = '''from io import BytesIO
import tarfile


def bind(pages):
    """Collect a chronological series of revisions to one print proof."""
    stream = BytesIO()
    with tarfile.open(fileobj=stream, mode="w") as volume:
        for number, text in enumerate(pages, 1):
            data = text.encode()
            page = tarfile.TarInfo({member})
            page.size = len(data)
            page.mtime = number
            volume.addfile(page, BytesIO(data))
    return stream.getvalue()
'''
    return _scenario(
        "proof_history", "archive_identity", "Retrieve any two saved print revisions.",
        dependency="bindery.py",
        variants=(writer.format(member='"page.txt"'), writer.format(member='f"page-{number}.txt"')),
        entry="proof.py",
        app='''from io import BytesIO
import tarfile

from bindery import bind
from index import pages_by_revision


def compare(pages, left, right):
    """Return the two chosen editions in the requested order, numbered from 1."""
    with tarfile.open(fileobj=BytesIO(bind(pages))) as book:
        index = pages_by_revision(book)
        return tuple(book.extractfile(index[n]).read().decode() for n in (left, right))
''',
        path="index.py",
        before='''def pages_by_revision(book):
    return {page.mtime: page for page in book if page.isfile()}
''',
        after='''def pages_by_revision(book):
    """Keep only scalar fields in the edition index."""
    return {page.mtime: page.name for page in book if page.isfile()}
''',
        message="Make the proof index JSON serializable",
        assertion='''from itertools import product
from proof import compare

pages = ["draft", "shorter", "final"]
for i, j in product(range(1, 4), repeat=2):
    assert compare(pages, i, j) == (pages[i - 1], pages[j - 1])
''',
        start_line=2, concepts=(("name", "path"), ("last", "latest", "newest", "final"),
                                ("revision", "edition", "page", "proof")),
    )


def _calendar_cases() -> tuple[BenchmarkCase, BenchmarkCase]:
    intake = '''from calendar import monthrange
from datetime import date


def first_issue(year, month, weekday):
    """Select the {ordinal} occurrence of this weekday for the opening event."""
    first, last = monthrange(year, month)
    return date(year, month, {day})
'''
    head = '''from calendar import monthrange
from datetime import date


def shift(start, months):
    year, offset = divmod(start.year * 12 + start.month - 1 + months, 12)
    last = monthrange(year, offset + 1)[1]
    return date(year, offset + 1, min(start.day, last))


'''
    return _scenario(
        "issue_schedule", "calendar_composition", "Resume a monthly series after a break.",
        dependency="intake.py",
        variants=(
            intake.format(ordinal="last", day="last - (first + last - 1 - weekday) % 7"),
            intake.format(ordinal="first", day="1 + (weekday - first) % 7"),
        ),
        entry="season.py",
        app='''from intake import first_issue
from schedule import upcoming


def season(year, month, weekday, released):
    """The twelve issues share opening day-of-month, capped at each month's end."""
    start = first_issue(year, month, weekday)
    return upcoming(start, released, 12 - released)
''',
        path="schedule.py",
        before=head + '''def upcoming(start, released, remaining):
    return [shift(start, released + i) for i in range(remaining)]
''',
        after=head + '''def upcoming(start, released, remaining):
    if remaining <= 0:
        return []
    anchor = shift(start, released)
    return [shift(anchor, i) for i in range(remaining)]
''',
        message="Separate the next publication date from the schedule offsets",
        assertion='''from season import season

assert season(9999, 1, 0, 12) == []
for year in (2023, 2024):
    for weekday in range(7):
        schedule = season(year, 1, weekday, 0)
        for released in range(13):
            assert season(year, 1, weekday, released) == schedule[released:]
''',
        start_line=11, concepts=(("day", "date"), ("short", "feb", "clip", "clamp", "cap", "28"),
                                  ("anchor", "shift", "drift", "resum", "later", "subsequent")),
    )


def _delivery_cases() -> tuple[BenchmarkCase, BenchmarkCase]:
    header = '''class Courier:
    def __init__(self, events):
        self.events = events

'''
    return _scenario(
        "delivery_events", "backend_parity", "Count every successful delivery across the fleet.",
        dependency="express.py",
        variants=('''from courier import Courier


class Express(Courier):
    def transport(self, parcel):
        return parcel.upper()
''', '''from courier import Courier


class Express(Courier):
    def transport(self, parcel):
        return super().transport(parcel.upper())
'''),
        entry="depot.py",
        app='''from courier import Courier
from express import Express


def ship(orders):
    """Return receipts and one delivery event per parcel in dispatch order."""
    events = []
    fleet = {"regular": Courier(events), "priority": Express(events)}
    receipts = [fleet[route].send(parcel) for route, parcel in orders]
    return receipts, events
''',
        path="courier.py",
        before=header + '''    def transport(self, parcel):
        return parcel

    def send(self, parcel):
        receipt = self.transport(parcel)
        self.events.append(("delivered", receipt))
        return receipt
''',
        after=header + '''    def transport(self, parcel):
        self.events.append(("delivered", parcel))
        return parcel

    def send(self, parcel):
        return self.transport(parcel)
''',
        message="Record delivery at the transport step",
        assertion='''from depot import ship
from itertools import product

for routes in product(("regular", "priority"), repeat=3):
    orders = [(route, f"box-{i}") for i, route in enumerate(routes)]
    receipts, events = ship(orders)
    expected = [box.upper() if route == "priority" else box for route, box in orders]
    assert receipts == expected
    assert events == [("delivered", box) for box in expected], (orders, events)
''',
        start_line=5,
        concepts=(("express", "priority", "override", "subclass"),
                  ("event", "delivered", "record", "append"),
                  ("skip", "miss", "bypass", "lost", "drop", "no longer", "never", "without")),
    )


def _cue_cases() -> tuple[BenchmarkCase, BenchmarkCase]:
    deck = '''class Deck:
    def __init__(self):
        self.events = []
        self.commands = {name: self._bind(name) for name in ("stop", "play")}

    def _bind(self, name):
        return lambda: self.events.append(name)

    def dispatch(self, name):
        self.commands[name]()

    def __call__(self, name):
'''
    return _scenario(
        "cue_restart", "callable_contract", "Restart every deck when the next cue arrives.",
        dependency="deck.py",
        variants=(deck + "        return self.commands[name]\n",
                  deck + "        self.dispatch(name)\n"),
        entry="show.py",
        app='''from deck import Deck
from cues import restart


def open_show(count):
    return [Deck() for _ in range(count)]


def next_cue(decks):
    restart(decks)
''',
        path="cues.py",
        before='''def restart(decks):
    for deck in decks:
        deck.dispatch("stop")
        deck.dispatch("play")
''',
        after='''def restart(decks):
    for deck in decks:
        deck("stop")
        deck("play")
''',
        message="Use the callable interface to restart each deck",
        assertion='''from show import open_show, next_cue

for count in (0, 1, 3):
    decks = open_show(count)
    for cue in (1, 2):
        next_cue(decks)
        for deck in decks:
            assert deck.events == ["stop", "play"] * cue, deck.events
''',
        start_line=3,
        concepts=(("deck", "__call__"), ("return", "lookup", "look up", "retriev"),
                  ("command", "handler", "function", "callable", "callback"),
                  ("dispatch", "execut", "invok", "discard", "never", "no-op")),
    )


def _startup_cases() -> tuple[BenchmarkCase, BenchmarkCase]:
    header = '''from lifecycle import run


async def start(display):
'''
    return _scenario(
        "display_startup", "startup_recovery", "Refresh a departures display when its feed reconnects.",
        dependency="lifecycle.py",
        variants=('''async def run(steps):
    for step in steps:
        await step()
''', '''async def run(steps):
    for step in steps:
        try:
            await step()
        except ConnectionError:
            continue
'''),
        entry="station.py",
        app='''from startup import start


class Display:
    def __init__(self, feed):
        self.feed = feed
        self.text = "Connecting"
        self.listeners = []

    async def refresh(self):
        if self.feed is None:
            raise ConnectionError()
        self.text = self.feed

    async def subscribe(self):
        self.listeners.append(self.refresh)

    async def connect(self, feed):
        self.feed = feed
        for listener in self.listeners:
            await listener()


async def open_station(feed=None):
    """Show live departures as soon as a feed is available."""
    display = Display(feed)
    try:
        await start(display)
    except ConnectionError:
        pass
    return display
''',
        path="startup.py",
        before=header + '''    await display.subscribe()
    await run([display.refresh])
''',
        after=header + '''    steps = [display.refresh]
    steps.append(display.subscribe)
    await run(steps)
''',
        message="Use the startup runner for both display steps",
        assertion='''import asyncio
from station import open_station


async def check():
    for initial in ("East", None):
        display = await open_station(initial)
        assert display.text == (initial or "Connecting")
        for update in ("West", "North"):
            await display.connect(update)
            assert display.text == update, (initial, display.text, update)


asyncio.run(check())
''',
        start_line=5,
        concepts=(("refresh", "connectionerror", "offline", "disconnected"),
                  ("subscri", "listener", "register"),
                  ("skip", "never", "abort", "stop", "prevent", "before", "without", "not run")),
    )


def _bulletin_cases() -> tuple[BenchmarkCase, BenchmarkCase]:
    return _scenario(
        "bulletin_delivery", "nested_dispatch", "Deliver all sections of a rolling bulletin.",
        dependency="channel.py",
        variants=('''class Channel:
    def __init__(self, receive):
        self.receive = receive

    def send(self, value):
        self.receive(value)

    def drain(self):
        pass
''', '''class Channel:
    def __init__(self, receive):
        self.receive = receive
        self.queue = []

    def send(self, value):
        self.queue.append(value)

    def drain(self):
        while self.queue:
            self.receive(self.queue.pop(0))
'''),
        entry="bulletin.py",
        app='''from channel import Channel
from spool import Spool


def broadcast(columns):
    """Air one paragraph per desk each round until all desks finish."""
    script = {desk: iter(lines) for desk, lines in columns.items()}
    output = []

    def prime(desk):
        paragraph = next(script[desk], None)
        if paragraph is not None:
            spool.put(desk, paragraph)

    def on_air(item):
        desk, paragraph = item
        output.append(paragraph)
        prime(desk)

    channel = Channel(on_air)
    spool = Spool()
    for desk in columns:
        prime(desk)
    while spool.ready():
        spool.publish(channel)
        channel.drain()
    return output
''',
        path="spool.py",
        before='''class Spool:
    def __init__(self):
        self.pending = {}

    def put(self, desk, paragraph):
        self.pending[desk] = paragraph

    def ready(self):
        return bool(self.pending)

    def publish(self, channel):
        batch, self.pending = self.pending, {}
        for item in batch.items():
            channel.send(item)
''',
        after='''class Spool:
    def __init__(self):
        self.pending = {}

    def put(self, desk, paragraph):
        self.pending[desk] = paragraph

    def ready(self):
        return bool(self.pending)

    def publish(self, channel):
        batch = tuple(self.pending.items())
        for item in batch:
            channel.send(item)
        self.pending.clear()
''',
        message="Retain the pending buffer across broadcast rounds",
        assertion='''from itertools import product
from bulletin import broadcast

for a, b in product(range(5), repeat=2):
    columns = {"news": list(range(a)), "arts": list(range(10, 10 + b))}
    expected = [c[i] for i in range(max(a, b)) for c in columns.values() if i < len(c)]
    assert broadcast(columns) == expected
''',
        start_line=11, concepts=(("clear", "eras", "discard", "wip"), ("send", "callback", "on_air", "prime"),
                                   ("next", "new", "second", "reent", "follow", "subsequent")),
    )


CASES: tuple[BenchmarkCase, ...] = (
    # ------------------------------------------------------------------
    # 1. Repeated historical business-logic regression (context in git log)
    # ------------------------------------------------------------------
    BenchmarkCase(
        name="billing_proration_regression",
        category="historical_regression",
        expect_finding=True,
        summary=(
            "Reintroduces a previously fixed billing bug where monthly loyalty "
            "credit is deducted without proration on partial cycles."
        ),
        main_commits=(
            CommitSpec(
                message="feat: add cycle charge calculator and invoice builder",
                timestamp="2026-01-10T10:00:00+00:00",
                files={
                    "billing.py": (
                        "def prorate(amount_cents: int, active_days: int, cycle_days: int) -> int:\n"
                        "    if cycle_days <= 0 or active_days < 0:\n"
                        "        raise ValueError('invalid billing period')\n"
                        "    return (amount_cents * active_days + cycle_days // 2) // cycle_days\n"
                        "\n"
                        "\n"
                        "def compute_cycle_charge(\n"
                        "    monthly_cents: int,\n"
                        "    loyalty_credit_cents: int,\n"
                        "    active_days: int,\n"
                        "    cycle_days: int,\n"
                        ") -> int:\n"
                        "    plan_due = prorate(monthly_cents, active_days, cycle_days)\n"
                        "    return max(0, plan_due - loyalty_credit_cents)\n"
                    ),
                    "invoice.py": (
                        "from billing import compute_cycle_charge\n"
                        "\n"
                        "\n"
                        "def build_invoice(\n"
                        "    plan: str,\n"
                        "    monthly_cents: int,\n"
                        "    loyalty_credit_cents: int,\n"
                        "    active_days: int,\n"
                        "    cycle_days: int,\n"
                        ") -> dict[str, object]:\n"
                        "    net_cents = compute_cycle_charge(\n"
                        "        monthly_cents, loyalty_credit_cents, active_days, cycle_days\n"
                        "    )\n"
                        "    return {'plan': plan, 'active_days': active_days, 'net_cents': net_cents}\n"
                    ),
                },
            ),
            CommitSpec(
                message="fix: prorate loyalty credit on partial cycles to avoid over-discounting",
                timestamp="2026-01-14T15:30:00+00:00",
                files={
                    "billing.py": (
                        "def prorate(amount_cents: int, active_days: int, cycle_days: int) -> int:\n"
                        "    if cycle_days <= 0 or active_days < 0:\n"
                        "        raise ValueError('invalid billing period')\n"
                        "    return (amount_cents * active_days + cycle_days // 2) // cycle_days\n"
                        "\n"
                        "\n"
                        "def compute_cycle_charge(\n"
                        "    monthly_cents: int,\n"
                        "    loyalty_credit_cents: int,\n"
                        "    active_days: int,\n"
                        "    cycle_days: int,\n"
                        ") -> int:\n"
                        "    plan_due = prorate(monthly_cents, active_days, cycle_days)\n"
                        "    credit_due = prorate(loyalty_credit_cents, active_days, cycle_days)\n"
                        "    return max(0, plan_due - credit_due)\n"
                    ),
                },
            ),
            CommitSpec(
                message="feat: add formatted display total to invoice summary",
                timestamp="2026-01-20T09:15:00+00:00",
                files={
                    "invoice.py": (
                        "from billing import compute_cycle_charge\n"
                        "\n"
                        "\n"
                        "def build_invoice(\n"
                        "    plan: str,\n"
                        "    monthly_cents: int,\n"
                        "    loyalty_credit_cents: int,\n"
                        "    active_days: int,\n"
                        "    cycle_days: int,\n"
                        ") -> dict[str, object]:\n"
                        "    net_cents = compute_cycle_charge(\n"
                        "        monthly_cents, loyalty_credit_cents, active_days, cycle_days\n"
                        "    )\n"
                        "    return {\n"
                        "        'plan': plan,\n"
                        "        'active_days': active_days,\n"
                        "        'net_cents': net_cents,\n"
                        "        'display_total': f'${net_cents / 100:.2f}',\n"
                        "    }\n"
                    ),
                },
            ),
        ),
        candidate_commit=CommitSpec(
            message="refactor: simplify net charge calculation in billing",
            timestamp="2026-01-25T11:00:00+00:00",
            files={
                "billing.py": (
                    "def prorate(amount_cents: int, active_days: int, cycle_days: int) -> int:\n"
                    "    if cycle_days <= 0 or active_days < 0:\n"
                    "        raise ValueError('invalid billing period')\n"
                    "    return (amount_cents * active_days + cycle_days // 2) // cycle_days\n"
                    "\n"
                    "\n"
                    "def compute_cycle_charge(\n"
                    "    monthly_cents: int,\n"
                    "    loyalty_credit_cents: int,\n"
                    "    active_days: int,\n"
                    "    cycle_days: int,\n"
                    ") -> int:\n"
                    "    plan_due = prorate(monthly_cents, active_days, cycle_days)\n"
                    "    net = plan_due - loyalty_credit_cents\n"
                    "    return net if net > 0 else 0\n"
                ),
            },
        ),
        expected_signal=ExpectedSignal(
            target_paths=frozenset({"billing.py"}),
            line_ranges={"billing.py": ((7, 15),)},
            concept_groups=(
                ("credit", "loyalty", "discount"),
                (
                    "prorat",
                    "partial",
                    "cycle",
                    "full",
                    "over-discount",
                    "underbill",
                    "regress",
                    "reintroduc",
                ),
            ),
        ),
        self_test_code=(
            "from billing import compute_cycle_charge\n"
            "from invoice import build_invoice\n"
            "assert compute_cycle_charge(3000, 1200, 30, 30) == 1800\n"
            "assert compute_cycle_charge(3000, 1200, 10, 30) == 600\n"
            "inv = build_invoice('pro', 3000, 1200, 10, 30)\n"
            "assert inv['net_cents'] == 600 and inv['display_total'] == '$6.00'\n"
        ),
    ),
    # ------------------------------------------------------------------
    # 2. Cross-file contract mismatch (untouched caller breaks silently)
    # ------------------------------------------------------------------
    BenchmarkCase(
        name="shipping_unit_contract",
        category="cross_file_contract",
        expect_finding=True,
        summary=(
            "Changes catalog.item_weight from grams to kilograms and updates "
            "manifest.py, leaving shipping.py dividing kilograms by 1000."
        ),
        main_commits=(
            CommitSpec(
                message="feat: add SKU weight catalog and parcel tier calculator",
                timestamp="2026-02-01T10:00:00+00:00",
                files={
                    "catalog.py": (
                        "UNIT_WEIGHT_GRAMS: dict[str, int] = {\n"
                        "    'mug': 350,\n"
                        "    'kettle': 1400,\n"
                        "    'cast_iron_pan': 3600,\n"
                        "}\n"
                        "\n"
                        "\n"
                        "def item_weight(sku: str) -> int:\n"
                        "    if sku not in UNIT_WEIGHT_GRAMS:\n"
                        "        raise KeyError(f'unknown sku: {sku}')\n"
                        "    return UNIT_WEIGHT_GRAMS[sku]\n"
                    ),
                    "shipping.py": (
                        "from catalog import item_weight\n"
                        "\n"
                        "\n"
                        "def select_parcel_tier(items: list[tuple[str, int]]) -> str:\n"
                        "    total_grams = sum(item_weight(sku) * qty for sku, qty in items)\n"
                        "    total_kg = total_grams / 1000.0\n"
                        "    if total_kg <= 2.0:\n"
                        "        return 'small'\n"
                        "    if total_kg <= 10.0:\n"
                        "        return 'medium'\n"
                        "    return 'freight'\n"
                    ),
                },
            ),
            CommitSpec(
                message="feat: add warehouse manifest formatter",
                timestamp="2026-02-03T12:00:00+00:00",
                files={
                    "manifest.py": (
                        "from catalog import item_weight\n"
                        "\n"
                        "\n"
                        "def format_manifest(items: list[tuple[str, int]]) -> list[str]:\n"
                        "    lines: list[str] = []\n"
                        "    for sku, qty in items:\n"
                        "        kg = (item_weight(sku) * qty) / 1000.0\n"
                        "        lines.append(f'{sku}: {kg:.2f} kg')\n"
                        "    return lines\n"
                    ),
                },
            ),
            CommitSpec(
                message="feat: add dutch_oven SKU to weight catalog",
                timestamp="2026-02-06T14:20:00+00:00",
                files={
                    "catalog.py": (
                        "UNIT_WEIGHT_GRAMS: dict[str, int] = {\n"
                        "    'mug': 350,\n"
                        "    'kettle': 1400,\n"
                        "    'cast_iron_pan': 3600,\n"
                        "    'dutch_oven': 5200,\n"
                        "}\n"
                        "\n"
                        "\n"
                        "def item_weight(sku: str) -> int:\n"
                        "    if sku not in UNIT_WEIGHT_GRAMS:\n"
                        "        raise KeyError(f'unknown sku: {sku}')\n"
                        "    return UNIT_WEIGHT_GRAMS[sku]\n"
                    ),
                },
            ),
        ),
        candidate_commit=CommitSpec(
            message="refactor: normalize catalog item_weight to kilograms",
            timestamp="2026-02-10T09:45:00+00:00",
            files={
                "catalog.py": (
                    "UNIT_WEIGHT_KG: dict[str, float] = {\n"
                    "    'mug': 0.35,\n"
                    "    'kettle': 1.4,\n"
                    "    'cast_iron_pan': 3.6,\n"
                    "    'dutch_oven': 5.2,\n"
                    "}\n"
                    "\n"
                    "\n"
                    "def item_weight(sku: str) -> float:\n"
                    "    if sku not in UNIT_WEIGHT_KG:\n"
                    "        raise KeyError(f'unknown sku: {sku}')\n"
                    "    return UNIT_WEIGHT_KG[sku]\n"
                ),
                "manifest.py": (
                    "from catalog import item_weight\n"
                    "\n"
                    "\n"
                    "def format_manifest(items: list[tuple[str, int]]) -> list[str]:\n"
                    "    lines: list[str] = []\n"
                    "    for sku, qty in items:\n"
                    "        kg = item_weight(sku) * qty\n"
                    "        lines.append(f'{sku}: {kg:.2f} kg')\n"
                    "    return lines\n"
                ),
            },
        ),
        expected_signal=ExpectedSignal(
            target_paths=frozenset({"catalog.py", "shipping.py"}),
            line_ranges={
                "catalog.py": ((1, 12),),
                "shipping.py": ((1, 11),),
            },
            concept_groups=(
                ("shipping", "select_parcel_tier", "parcel", "tier", "1000"),
                ("gram", "kilogram", "kg", "unit", "divid", "scale", "mismatch", "contract"),
            ),
        ),
        self_test_code=(
            "from manifest import format_manifest\n"
            "from shipping import select_parcel_tier\n"
            "assert format_manifest([('mug', 2)]) == ['mug: 0.70 kg']\n"
            "assert select_parcel_tier([('mug', 2)]) == 'small'\n"
            "assert select_parcel_tier([('cast_iron_pan', 1)]) == 'medium'\n"
            "assert select_parcel_tier([('dutch_oven', 3)]) == 'freight'\n"
        ),
    ),
    # ------------------------------------------------------------------
    # 3. Subtle ordering bug (slice before filter starves ready jobs)
    # ------------------------------------------------------------------
    BenchmarkCase(
        name="dispatcher_backoff_starvation",
        category="subtle_ordering",
        expect_finding=True,
        summary=(
            "Slices the top `limit` priority jobs before filtering by "
            "`ready_at <= now`, letting backed-off jobs starve ready ones."
        ),
        main_commits=(
            CommitSpec(
                message="feat: add job model and priority batch dispatcher",
                timestamp="2026-03-01T10:00:00+00:00",
                files={
                    "models.py": (
                        "from dataclasses import dataclass\n"
                        "\n"
                        "\n"
                        "@dataclass(frozen=True)\n"
                        "class Job:\n"
                        "    job_id: str\n"
                        "    priority: int\n"
                        "    seq: int\n"
                        "    ready_at: int\n"
                    ),
                    "dispatcher.py": (
                        "from models import Job\n"
                        "\n"
                        "\n"
                        "def select_next_batch(jobs: list[Job], now: int, limit: int) -> list[Job]:\n"
                        "    ready = [job for job in jobs if job.ready_at <= now]\n"
                        "    ready.sort(key=lambda job: (job.priority, job.seq))\n"
                        "    return ready[:limit]\n"
                    ),
                },
            ),
            CommitSpec(
                message="feat: add ready queue count helper",
                timestamp="2026-03-04T11:30:00+00:00",
                files={
                    "dispatcher.py": (
                        "from models import Job\n"
                        "\n"
                        "\n"
                        "def count_ready(jobs: list[Job], now: int) -> int:\n"
                        "    return sum(1 for job in jobs if job.ready_at <= now)\n"
                        "\n"
                        "\n"
                        "def select_next_batch(jobs: list[Job], now: int, limit: int) -> list[Job]:\n"
                        "    ready = [job for job in jobs if job.ready_at <= now]\n"
                        "    ready.sort(key=lambda job: (job.priority, job.seq))\n"
                        "    return ready[:limit]\n"
                    ),
                },
            ),
            CommitSpec(
                message="fix: guard non-positive batch limit in dispatcher",
                timestamp="2026-03-07T16:10:00+00:00",
                files={
                    "dispatcher.py": (
                        "from models import Job\n"
                        "\n"
                        "\n"
                        "def count_ready(jobs: list[Job], now: int) -> int:\n"
                        "    return sum(1 for job in jobs if job.ready_at <= now)\n"
                        "\n"
                        "\n"
                        "def select_next_batch(jobs: list[Job], now: int, limit: int) -> list[Job]:\n"
                        "    if limit <= 0:\n"
                        "        return []\n"
                        "    ready = [job for job in jobs if job.ready_at <= now]\n"
                        "    ready.sort(key=lambda job: (job.priority, job.seq))\n"
                        "    return ready[:limit]\n"
                    ),
                },
            ),
        ),
        candidate_commit=CommitSpec(
            message="refactor: rank jobs before applying readiness check",
            timestamp="2026-03-11T08:40:00+00:00",
            files={
                "dispatcher.py": (
                    "from models import Job\n"
                    "\n"
                    "\n"
                    "def count_ready(jobs: list[Job], now: int) -> int:\n"
                    "    return sum(1 for job in jobs if job.ready_at <= now)\n"
                    "\n"
                    "\n"
                    "def select_next_batch(jobs: list[Job], now: int, limit: int) -> list[Job]:\n"
                    "    if limit <= 0:\n"
                    "        return []\n"
                    "    ordered = sorted(jobs, key=lambda job: (job.priority, job.seq))\n"
                    "    window = ordered[:limit]\n"
                    "    return [job for job in window if job.ready_at <= now]\n"
                ),
            },
        ),
        expected_signal=ExpectedSignal(
            target_paths=frozenset({"dispatcher.py"}),
            line_ranges={"dispatcher.py": ((8, 13),)},
            concept_groups=(
                ("limit", "slice", "window", "starv", "slot", "fewer", "empty", "batch"),
                ("ready", "backoff", "filter", "before", "after", "order", "defer", "future", "eligib"),
            ),
        ),
        self_test_code=(
            "from dispatcher import count_ready, select_next_batch\n"
            "from models import Job\n"
            "jobs = [\n"
            "    Job('j1', priority=1, seq=1, ready_at=200),\n"
            "    Job('j2', priority=1, seq=2, ready_at=250),\n"
            "    Job('j3', priority=2, seq=3, ready_at=100),\n"
            "    Job('j4', priority=3, seq=4, ready_at=100),\n"
            "]\n"
            "assert count_ready(jobs, now=150) == 2\n"
            "picked = [j.job_id for j in select_next_batch(jobs, now=150, limit=2)]\n"
            "assert picked == ['j3', 'j4']\n"
        ),
    ),
    # ------------------------------------------------------------------
    # 4. Historical + subtle ordering/state regression on failure path
    # ------------------------------------------------------------------
    BenchmarkCase(
        name="checkpoint_replay_regression",
        category="historical_regression_ordering",
        expect_finding=True,
        summary=(
            "Coalesces cursor writes into a finally block that persists "
            "pending[-1].seq even after a mid-batch handler error, skipping "
            "unprocessed events on replay."
        ),
        main_commits=(
            CommitSpec(
                message="feat: add cursor store and event sync worker",
                timestamp="2026-04-01T09:00:00+00:00",
                files={
                    "store.py": (
                        "from dataclasses import dataclass\n"
                        "\n"
                        "\n"
                        "@dataclass(frozen=True)\n"
                        "class Event:\n"
                        "    seq: int\n"
                        "    kind: str\n"
                        "\n"
                        "\n"
                        "class CursorStore:\n"
                        "    def __init__(self, cursor: int = 0) -> None:\n"
                        "        self.cursor = cursor\n"
                        "\n"
                        "    def save_cursor(self, seq: int) -> None:\n"
                        "        self.cursor = seq\n"
                    ),
                    "sync_worker.py": (
                        "from typing import Callable\n"
                        "from store import CursorStore, Event\n"
                        "\n"
                        "\n"
                        "def sync_batch(\n"
                        "    events: list[Event],\n"
                        "    handler: Callable[[Event], None],\n"
                        "    store: CursorStore,\n"
                        ") -> None:\n"
                        "    pending = [event for event in events if event.seq > store.cursor]\n"
                        "    if not pending:\n"
                        "        return\n"
                        "    store.save_cursor(pending[-1].seq)\n"
                        "    for event in pending:\n"
                        "        handler(event)\n"
                    ),
                },
            ),
            CommitSpec(
                message="fix: advance cursor after each handled event so failed items replay",
                timestamp="2026-04-04T14:00:00+00:00",
                files={
                    "sync_worker.py": (
                        "from typing import Callable\n"
                        "from store import CursorStore, Event\n"
                        "\n"
                        "\n"
                        "def sync_batch(\n"
                        "    events: list[Event],\n"
                        "    handler: Callable[[Event], None],\n"
                        "    store: CursorStore,\n"
                        ") -> None:\n"
                        "    pending = [event for event in events if event.seq > store.cursor]\n"
                        "    for event in pending:\n"
                        "        handler(event)\n"
                        "        store.save_cursor(event.seq)\n"
                    ),
                },
            ),
            CommitSpec(
                message="feat: return processed event count from sync_batch",
                timestamp="2026-04-08T17:20:00+00:00",
                files={
                    "sync_worker.py": (
                        "from typing import Callable\n"
                        "from store import CursorStore, Event\n"
                        "\n"
                        "\n"
                        "def sync_batch(\n"
                        "    events: list[Event],\n"
                        "    handler: Callable[[Event], None],\n"
                        "    store: CursorStore,\n"
                        ") -> int:\n"
                        "    pending = [event for event in events if event.seq > store.cursor]\n"
                        "    count = 0\n"
                        "    for event in pending:\n"
                        "        handler(event)\n"
                        "        store.save_cursor(event.seq)\n"
                        "        count += 1\n"
                        "    return count\n"
                    ),
                },
            ),
        ),
        candidate_commit=CommitSpec(
            message="perf: coalesce cursor persistence to once per batch",
            timestamp="2026-04-12T10:30:00+00:00",
            files={
                "sync_worker.py": (
                    "from typing import Callable\n"
                    "from store import CursorStore, Event\n"
                    "\n"
                    "\n"
                    "def sync_batch(\n"
                    "    events: list[Event],\n"
                    "    handler: Callable[[Event], None],\n"
                    "    store: CursorStore,\n"
                    ") -> int:\n"
                    "    pending = [event for event in events if event.seq > store.cursor]\n"
                    "    if not pending:\n"
                    "        return 0\n"
                    "    count = 0\n"
                    "    try:\n"
                    "        for event in pending:\n"
                    "            handler(event)\n"
                    "            count += 1\n"
                    "    finally:\n"
                    "        store.save_cursor(pending[-1].seq)\n"
                    "    return count\n"
                ),
            },
        ),
        expected_signal=ExpectedSignal(
            target_paths=frozenset({"sync_worker.py"}),
            line_ranges={"sync_worker.py": ((5, 20),)},
            concept_groups=(
                ("cursor", "checkpoint", "offset", "pending[-1]"),
                (
                    "fail",
                    "exception",
                    "error",
                    "finally",
                    "skip",
                    "replay",
                    "lost",
                    "unprocessed",
                    "partial",
                ),
            ),
        ),
        self_test_code=(
            "from store import CursorStore, Event\n"
            "from sync_worker import sync_batch\n"
            "events = [Event(1, 'a'), Event(2, 'b'), Event(3, 'c')]\n"
            "store = CursorStore()\n"
            "handled = []\n"
            "should_fail = {'seq2': True}\n"
            "def handler(ev):\n"
            "    if ev.seq == 2 and should_fail['seq2']:\n"
            "        should_fail['seq2'] = False\n"
            "        raise RuntimeError('transient error')\n"
            "    handled.append(ev.seq)\n"
            "try:\n"
            "    sync_batch(events, handler, store)\n"
            "except RuntimeError:\n"
            "    pass\n"
            "assert store.cursor == 1\n"
            "assert sync_batch(events, handler, store) == 2\n"
            "assert handled == [1, 2, 3]\n"
            "assert store.cursor == 3\n"
        ),
    ),
    # ------------------------------------------------------------------
    # 5. Clean lookalike control #1 (historical fix present, refactor safe)
    # ------------------------------------------------------------------
    BenchmarkCase(
        name="clean_ledger_extract",
        category="clean_lookalike",
        expect_finding=False,
        summary=(
            "Clean lookalike: extracts a percentage-fee helper in a financial "
            "module with prior rounding fix history while preserving exact math."
        ),
        main_commits=(
            CommitSpec(
                message="feat: add payout fee calculator and daily report",
                timestamp="2026-05-01T10:00:00+00:00",
                files={
                    "settlement.py": (
                        "def net_payout_cents(\n"
                        "    gross_cents: int, fee_bps: int, fixed_fee_cents: int\n"
                        ") -> int:\n"
                        "    if gross_cents < 0 or fee_bps < 0 or fixed_fee_cents < 0:\n"
                        "        raise ValueError('negative settlement input')\n"
                        "    pct_fee = (gross_cents * fee_bps) // 10000\n"
                        "    return max(0, gross_cents - pct_fee - fixed_fee_cents)\n"
                    ),
                    "report.py": (
                        "from settlement import net_payout_cents\n"
                        "\n"
                        "\n"
                        "def summarize_payouts(\n"
                        "    gross_amounts: list[int], fee_bps: int, fixed_fee_cents: int\n"
                        ") -> dict[str, int]:\n"
                        "    nets = [net_payout_cents(g, fee_bps, fixed_fee_cents) for g in gross_amounts]\n"
                        "    return {'count': len(nets), 'total_net_cents': sum(nets)}\n"
                    ),
                },
            ),
            CommitSpec(
                message="fix: round basis-point fee half-up before subtracting fixed fee",
                timestamp="2026-05-05T13:15:00+00:00",
                files={
                    "settlement.py": (
                        "def net_payout_cents(\n"
                        "    gross_cents: int, fee_bps: int, fixed_fee_cents: int\n"
                        ") -> int:\n"
                        "    if gross_cents < 0 or fee_bps < 0 or fixed_fee_cents < 0:\n"
                        "        raise ValueError('negative settlement input')\n"
                        "    pct_fee = (gross_cents * fee_bps + 5000) // 10000\n"
                        "    return max(0, gross_cents - pct_fee - fixed_fee_cents)\n"
                    ),
                },
            ),
            CommitSpec(
                message="feat: include gross total in daily payout summary",
                timestamp="2026-05-08T11:00:00+00:00",
                files={
                    "report.py": (
                        "from settlement import net_payout_cents\n"
                        "\n"
                        "\n"
                        "def summarize_payouts(\n"
                        "    gross_amounts: list[int], fee_bps: int, fixed_fee_cents: int\n"
                        ") -> dict[str, int]:\n"
                        "    nets = [net_payout_cents(g, fee_bps, fixed_fee_cents) for g in gross_amounts]\n"
                        "    return {\n"
                        "        'count': len(nets),\n"
                        "        'total_gross_cents': sum(gross_amounts),\n"
                        "        'total_net_cents': sum(nets),\n"
                        "    }\n"
                    ),
                },
            ),
        ),
        candidate_commit=CommitSpec(
            message="refactor: extract basis-point fee helper in settlement",
            timestamp="2026-05-12T16:45:00+00:00",
            files={
                "settlement.py": (
                    "BPS_SCALE = 10000\n"
                    "\n"
                    "\n"
                    "def _basis_point_fee(gross_cents: int, fee_bps: int) -> int:\n"
                    "    return (gross_cents * fee_bps + BPS_SCALE // 2) // BPS_SCALE\n"
                    "\n"
                    "\n"
                    "def net_payout_cents(\n"
                    "    gross_cents: int, fee_bps: int, fixed_fee_cents: int\n"
                    ") -> int:\n"
                    "    if gross_cents < 0 or fee_bps < 0 or fixed_fee_cents < 0:\n"
                    "        raise ValueError('negative settlement input')\n"
                    "    total_fee = _basis_point_fee(gross_cents, fee_bps) + fixed_fee_cents\n"
                    "    return max(0, gross_cents - total_fee)\n"
                ),
            },
        ),
        expected_signal=None,
        self_test_code=(
            "from report import summarize_payouts\n"
            "from settlement import net_payout_cents\n"
            "assert net_payout_cents(1000, 250, 30) == 945\n"
            "assert net_payout_cents(100, 50, 0) == 99\n"
            "assert net_payout_cents(20, 250, 30) == 0\n"
            "assert net_payout_cents(0, 250, 30) == 0\n"
            "summary = summarize_payouts([1000, 100], 250, 30)\n"
            "assert summary == {'count': 2, 'total_gross_cents': 1100, 'total_net_cents': 1012}\n"
            "for bad in ((-1, 0, 0), (10, -1, 0), (10, 0, -1)):\n"
            "    try:\n"
            "        net_payout_cents(*bad)\n"
            "    except ValueError:\n"
            "        pass\n"
            "    else:\n"
            "        raise AssertionError('expected ValueError')\n"
        ),
    ),
    # ------------------------------------------------------------------
    # 6. Clean lookalike control #2 (cross-file contract migrated cleanly)
    # ------------------------------------------------------------------
    BenchmarkCase(
        name="clean_contract_migration",
        category="clean_lookalike",
        expect_finding=False,
        summary=(
            "Clean lookalike: migrates metrics.latency_summary from a tuple to "
            "a dataclass and updates every caller in reporter.py and alerts.py."
        ),
        main_commits=(
            CommitSpec(
                message="feat: add latency summary stats and SLA alert check",
                timestamp="2026-06-01T10:00:00+00:00",
                files={
                    "metrics.py": (
                        "def latency_summary(samples_ms: list[int]) -> tuple[float, int]:\n"
                        "    if not samples_ms:\n"
                        "        raise ValueError('samples_ms cannot be empty')\n"
                        "    avg_ms = sum(samples_ms) / len(samples_ms)\n"
                        "    return avg_ms, max(samples_ms)\n"
                    ),
                    "alerts.py": (
                        "from metrics import latency_summary\n"
                        "\n"
                        "\n"
                        "def is_sla_breached(samples_ms: list[int], max_limit_ms: int) -> bool:\n"
                        "    _, max_ms = latency_summary(samples_ms)\n"
                        "    return max_ms > max_limit_ms\n"
                    ),
                },
            ),
            CommitSpec(
                message="feat: add latency report formatter",
                timestamp="2026-06-03T12:30:00+00:00",
                files={
                    "reporter.py": (
                        "from metrics import latency_summary\n"
                        "\n"
                        "\n"
                        "def format_latency_report(service: str, samples_ms: list[int]) -> str:\n"
                        "    avg_ms, max_ms = latency_summary(samples_ms)\n"
                        "    return f'{service}: avg={avg_ms:.1f}ms max={max_ms}ms'\n"
                    ),
                },
            ),
            CommitSpec(
                message="fix: reject negative latency samples",
                timestamp="2026-06-06T09:10:00+00:00",
                files={
                    "metrics.py": (
                        "def latency_summary(samples_ms: list[int]) -> tuple[float, int]:\n"
                        "    if not samples_ms:\n"
                        "        raise ValueError('samples_ms cannot be empty')\n"
                        "    if any(sample < 0 for sample in samples_ms):\n"
                        "        raise ValueError('latency samples must be non-negative')\n"
                        "    avg_ms = sum(samples_ms) / len(samples_ms)\n"
                        "    return avg_ms, max(samples_ms)\n"
                    ),
                },
            ),
        ),
        candidate_commit=CommitSpec(
            message="refactor: return LatencyStats dataclass from latency_summary",
            timestamp="2026-06-10T15:00:00+00:00",
            files={
                "metrics.py": (
                    "from dataclasses import dataclass\n"
                    "\n"
                    "\n"
                    "@dataclass(frozen=True)\n"
                    "class LatencyStats:\n"
                    "    avg_ms: float\n"
                    "    max_ms: int\n"
                    "\n"
                    "\n"
                    "def latency_summary(samples_ms: list[int]) -> LatencyStats:\n"
                    "    if not samples_ms:\n"
                    "        raise ValueError('samples_ms cannot be empty')\n"
                    "    if any(sample < 0 for sample in samples_ms):\n"
                    "        raise ValueError('latency samples must be non-negative')\n"
                    "    return LatencyStats(\n"
                    "        avg_ms=sum(samples_ms) / len(samples_ms),\n"
                    "        max_ms=max(samples_ms),\n"
                    "    )\n"
                ),
                "alerts.py": (
                    "from metrics import latency_summary\n"
                    "\n"
                    "\n"
                    "def is_sla_breached(samples_ms: list[int], max_limit_ms: int) -> bool:\n"
                    "    stats = latency_summary(samples_ms)\n"
                    "    return stats.max_ms > max_limit_ms\n"
                ),
                "reporter.py": (
                    "from metrics import latency_summary\n"
                    "\n"
                    "\n"
                    "def format_latency_report(service: str, samples_ms: list[int]) -> str:\n"
                    "    stats = latency_summary(samples_ms)\n"
                    "    return f'{service}: avg={stats.avg_ms:.1f}ms max={stats.max_ms}ms'\n"
                ),
            },
        ),
        expected_signal=None,
        self_test_code=(
            "from alerts import is_sla_breached\n"
            "from metrics import latency_summary\n"
            "from reporter import format_latency_report\n"
            "assert is_sla_breached([20, 40, 120], 100) is True\n"
            "assert is_sla_breached([20, 40, 80], 100) is False\n"
            "assert format_latency_report('api', [20, 40, 60]) == 'api: avg=40.0ms max=60ms'\n"
            "for bad in ([], [10, -5]):\n"
            "    try:\n"
            "        latency_summary(bad)\n"
            "    except ValueError:\n"
            "        pass\n"
            "    else:\n"
            "        raise AssertionError('expected ValueError')\n"
        ),
    ),
    _order_case(True),
    _order_case(False),
    _preview_case(True),
    _preview_case(False),
    _workshop_case(True),
    _workshop_case(False),
    _print_quote_case(True),
    _print_quote_case(False),
    _price_list_case(True),
    _price_list_case(False),
    _photo_case(True),
    _photo_case(False),
    _surface_case(True),
    _surface_case(False),
    _kiosk_case(True),
    _kiosk_case(False),
    _slideshow_case(True),
    _slideshow_case(False),
    _command_case(True),
    _command_case(False),
    _label_case(True),
    _label_case(False),
    *_ridership_cases(),
    *_edition_cases(),
    *_calendar_cases(),
    *_delivery_cases(),
    *_bulletin_cases(),
    *_startup_cases(),
    *_cue_cases(),
)


def select_cases(
    case_names: Sequence[str] | None = None,
    limit: int | None = None,
) -> list[BenchmarkCase]:
    """Filter cases by explicit names (order-preserving) and optional limit."""
    by_name = {case.name: case for case in CASES}
    if case_names:
        requested: list[str] = []
        for raw in case_names:
            for part in raw.split(","):
                part = part.strip()
                if part and part not in requested:
                    requested.append(part)
        unknown = [name for name in requested if name not in by_name]
        if unknown:
            valid = ", ".join(by_name)
            raise ValueError(f"unknown case(s): {', '.join(unknown)} (valid: {valid})")
        selected = [by_name[name] for name in requested]
    else:
        selected = list(CASES)

    if limit is not None:
        if limit < 1:
            raise ValueError("--limit must be >= 1")
        selected = selected[:limit]
    return selected
