#!/usr/bin/env python3
"""Compare the state that rezzy resolves with Synapse's, on random rooms.

    # in an environment where `import synapse` works
    python scripts/synapse_differential.py generate rooms.jsonl --rooms 100
    # anywhere
    python scripts/synapse_differential.py compare rooms.jsonl --rezzy PATH

`generate` writes complete histories with forks, bans, power changes and events
that a server must refuse. Synapse decides every state and every refusal.
`compare` asks rezzy for the state at the heads and before each merge, with and
without `--exact`, and exits with status 1 if any answer differs.

Some rooms start forking before they have power levels. Room version 1 is not in
the default list: rezzy's state resolution v1 is known to differ from Synapse.
"""

import argparse
import json
import random
import subprocess
import sys
import tempfile
from collections import Counter
from concurrent.futures import ProcessPoolExecutor
from pathlib import Path

VERSIONS = "2,6,8,10,11,12"
CREATE, MEMBER = "m.room.create", "m.room.member"
LEVELS, JOIN_RULES = "m.room.power_levels", "m.room.join_rules"
TOPIC, MESSAGE = "m.room.topic", "m.room.message"
ALICE, *OTHERS = USERS = ["@a:x", "@b:x", "@c:y", "@d:y", "@e:z"]


class Room:
    """One random room whose states and refusals come from Synapse."""

    def __init__(self, version, seed):
        # pylint: disable=import-outside-toplevel,import-error
        import synapse.event_auth  # first: synapse.state alone is circular
        from synapse.api.room_versions import KNOWN_ROOM_VERSIONS

        self.auth = synapse.event_auth
        self.version = KNOWN_ROOM_VERSIONS[version]
        self.rng = random.Random(f"{version}/{seed}")
        self.room_id = "!room:x"
        self.events = {}  # event ID -> Synapse event
        self.raw = {}  # event ID -> the fields rezzy reads
        self.after = {}  # event ID -> state after it
        self.refused = set()
        self.tips = []

    def auth_chain(self, ids):
        """Everything that `ids` cite, directly or not."""
        seen, todo = set(), list(ids)
        while todo:
            for cited in self.events[todo.pop()].auth_event_ids():
                if cited not in seen:
                    seen.add(cited)
                    todo.append(cited)
        return seen

    def resolve(self, states):
        """Resolve state maps with Synapse's resolver for this room version."""
        # pylint: disable=import-outside-toplevel,import-error
        from synapse.api.room_versions import StateResolutionVersions
        from synapse.state import v1, v2
        from synapse.storage.databases.main.event_federation import StateDifference
        from twisted.internet import defer

        if all(state == states[0] for state in states):
            return dict(states[0])
        room = self

        class Clock:
            """Synapse only sleeps to share the reactor."""

            async def sleep(self, _duration):
                """Do not wait."""

        class Store:
            """The two queries that the v2 resolver makes."""

            def get_events(self, ids, **_):
                """Known events by ID."""
                return defer.succeed(
                    {i: room.events[i] for i in ids if i in room.events}
                )

            def get_auth_chain_difference(self, _room_id, sets, conflicted, _extra):
                """The auth difference and, for v2.1, the conflicted subgraph."""
                chains = [room.auth_chain(ids) | set(ids) for ids in sets]
                between = set(conflicted or ())
                for i in room.auth_chain(conflicted or ()):
                    if room.auth_chain([i]) & between.intersection(conflicted):
                        between.add(i)
                difference = set.union(*chains) - set.intersection(*chains)
                return defer.succeed(StateDifference(difference, between))

        async def by_id(ids):
            return {i: self.events[i] for i in ids if i in self.events}

        if self.version.state_res == StateResolutionVersions.V1:
            work = v1.resolve_events_with_store(
                self.room_id, self.version, states, dict(self.events), by_id
            )
        else:
            work = v2.resolve_events_with_store(
                Clock(), self.room_id, self.version, states, dict(self.events), Store()
            )
        result = defer.ensureDeferred(work).result
        if not hasattr(result, "items"):
            result.raiseException()
        return dict(result)

    def before(self, prev):
        """The state that an event citing `prev` applies to."""
        return self.resolve([self.after[i] for i in prev]) if prev else {}

    def get_events(self, ids, **_):
        """The one query that Synapse makes to check an `auth_events` list."""
        # pylint: disable-next=import-outside-toplevel,import-error
        from twisted.internet import defer

        return defer.succeed({i: self.events[i] for i in ids})

    def allowed(self, event, cited, *, own=False):
        """Whether Synapse's auth rules allow `event`, given the events `cited`.

        `own` also checks the list itself, for the event's own `auth_events`.
        """
        # pylint: disable-next=import-outside-toplevel,import-error
        from twisted.internet import defer

        try:
            if own:
                check = self.auth.check_state_independent_auth_rules(self, event)
                failures = []
                defer.ensureDeferred(check).addErrback(failures.append)
                if failures:
                    return False
            if self.version.msc4291_room_ids_as_hashes:
                cited = {next(iter(self.events)), *cited}
            self.auth.check_state_dependent_auth_rules(
                event, [self.events[i] for i in cited]
            )
        except Exception:  # pylint: disable=broad-exception-caught
            return False
        return True

    def cite(self, event, state):
        """The auth events that the spec selects for `event` from `state`."""
        keys = sorted(self.auth.auth_types_for_event(self.version, event))
        if self.version.msc4291_room_ids_as_hashes:
            keys = [key for key in keys if key[0] != CREATE]
        return [state[key] for key in keys if key in state]

    def miscite(self, event, current):
        """`auth_events` that are out of date, incomplete or malformed."""
        rng, how = self.rng, self.rng.choice(["old", "old", "drop", "add"])
        if how == "old":  # permissions from earlier on
            return self.cite(event, self.after[rng.choice(list(self.after))])
        if how == "drop":
            return rng.sample(current, max(len(current) - 1, 0))
        first = next(iter(self.events))  # v12 forbids citing the create event
        states = [i for i, e in self.events.items() if e.is_state() and i != first]
        extra = rng.choice(states)
        return current if extra in current else [*current, extra]

    def build(self, fields):
        """A Synapse event; room versions 1 and 2 choose their own event IDs."""
        # pylint: disable=import-outside-toplevel,import-error
        from synapse.events import make_event_from_dict

        fields = dict(fields)
        if self.version.event_format == 1:
            fields["event_id"] = f"$e{len(self.events)}:x"
            for name in ("prev_events", "auth_events"):
                fields[name] = [[i, {}] for i in fields[name]]
        return make_event_from_dict(fields, self.version)

    def send(self, sender, kind, content, state_key, prev, *, force=False):
        """Add an event. One that must be refused is dropped unless `force` is set."""
        parents = [self.raw[i] for i in prev]
        newest = max((p["origin_server_ts"] for p in parents), default=1000)
        fields = {
            "type": kind,
            "sender": sender,
            "content": content,
            "origin_server_ts": newest + self.rng.randint(1, 9),
            "depth": 1 + max((p["depth"] for p in parents), default=0),
            "prev_events": prev,
            "auth_events": [],
            "hashes": {"sha256": "x"},
            "signatures": {},
        }
        if state_key is not None:
            fields["state_key"] = state_key
        if prev or not self.version.msc4291_room_ids_as_hashes:
            fields["room_id"] = self.room_id
        state = self.before(prev)
        event = self.build(fields)
        good = True
        if prev:
            current = self.cite(event, state)
            fields["auth_events"] = current
            if force and self.rng.random() < 0.6:
                fields["auth_events"] = self.miscite(event, current)
            event = self.build(fields)
            cited = fields["auth_events"]
            good = (
                self.refused.isdisjoint(cited)
                and self.allowed(event, cited, own=True)
                and self.allowed(event, current)
            )
            if not good and not force:
                return None
        elif self.version.msc4291_room_ids_as_hashes:
            self.room_id = "!" + event.event_id[1:]
        i = event.event_id
        self.events[i], self.raw[i], self.after[i] = event, fields, dict(state)
        if not good:
            self.refused.add(i)
        elif state_key is not None:
            self.after[i][kind, state_key] = i
        self.tips = [tip for tip in self.tips if tip not in prev] + [i]
        return i

    def levels(self, users):
        """Power levels; v12 must not list the creator."""
        own = {} if self.version.msc4289_creator_power_enabled else {ALICE: 100}
        choose = self.rng.choice
        return {
            "users": own | users,
            "ban": 50,
            "kick": choose([0, 50]),
            "invite": choose([0, 50]),
            "events": {TOPIC: choose([0, 50])},
        }

    def join_rules(self):
        """Join rules that this room version knows."""
        rules = ["public", "public", "invite"]
        rules += ["knock"] * self.version.knock_join_rule
        rules += ["restricted"] * (2 * self.version.restricted_join_rule)
        rules += ["knock_restricted"] * self.version.knock_restricted_join_rule
        rule = self.rng.choice(rules)
        allow = [{"type": "m.room_membership", "room_id": "!other:x"}]
        return {"join_rule": rule} | ({"allow": allow} if "restricted" in rule else {})

    def start(self, version, early):
        """Create the room and let everybody join."""
        content = {"room_version": version}
        if not self.version.implicit_room_creator:
            content["creator"] = ALICE
        last = self.send(ALICE, CREATE, content, "", [])
        last = self.send(ALICE, MEMBER, {"membership": "join"}, ALICE, [last])
        if early:
            last = self.send(ALICE, TOPIC, {"topic": "early"}, "", [last])
        levels = self.levels({"@b:x": 100, "@c:y": 50})
        last = self.send(ALICE, LEVELS, levels, "", [last])
        last = self.send(ALICE, JOIN_RULES, {"join_rule": "public"}, "", [last])
        for user in OTHERS:
            last = self.send(user, MEMBER, {"membership": "join"}, user, [last])

    def step(self, base, refusals):
        """Try to add one random event at the tips or somewhere older."""
        rng, prev = self.rng, [self.tips[0]]
        if len(self.tips) > 1:
            prev = rng.sample(self.tips, rng.choice([1, 1, len(self.tips)]))
        if rng.random() < 0.35:
            prev = [rng.choice(base + list(self.events)[8:])]
        sender, target, choice = rng.choice(USERS), rng.choice(USERS), rng.random()
        force = rng.random() < refusals
        event = (MESSAGE, {}, None)
        if choice < 0.3:
            kick = rng.choice(["ban", "leave", "invite"])
            event = (MEMBER, {"membership": kick}, target)
        elif choice < 0.5:
            knocks = ["knock"] * self.version.knock_join_rule
            content = {"membership": rng.choice(["join", "join", "leave", *knocks])}
            if content["membership"] == "join" and rng.random() < 0.5:
                content["join_authorised_via_users_server"] = target
            event = (MEMBER, content, sender)
        elif choice < 0.65:
            users = {user: rng.choice([0, 50, 100]) for user in OTHERS}
            event = (LEVELS, self.levels(users), "")
        elif choice < 0.75:
            event = (JOIN_RULES, self.join_rules(), "")
        elif choice < 0.9:
            event = (TOPIC, {"topic": str(len(self.events))}, "")
        self.send(sender, *event, prev, force=force)


def flat(state):
    """A state map as sorted `[type, state_key, event_id]` rows."""
    return sorted([*key, event_id] for key, event_id in state.items())


def generate_one(job):
    """One room as a JSON line, with the states Synapse gives."""
    version, seed, size, refusals = job
    room = Room(version, seed)
    early = seed % 2 == 0
    room.start(version, early)
    base = list(room.events)[1 if early else 6 :]
    for _ in range(size * 20):
        if len(room.events) >= size:
            break
        room.step(base, refusals)
    heads = room.tips
    merges = {
        i: flat(room.before(raw["prev_events"]))
        for i, raw in room.raw.items()
        if len(raw["prev_events"]) > 1
    }
    return json.dumps(
        {
            "version": version,
            "seed": seed,
            "events": [{"event_id": i} | raw for i, raw in room.raw.items()],
            "refused": sorted(room.refused),
            "end": flat(room.before(heads)),
            "before": merges,
        }
    )


def generate(args):
    """Write the rooms."""
    jobs = [
        (version, seed, args.size, args.refusals)
        for version in args.versions.split(",")
        for seed in range(args.start, args.start + args.rooms)
    ]
    with ProcessPoolExecutor(args.jobs) as pool:
        lines = list(pool.map(generate_one, jobs, chunksize=8))
    args.file.write_text("\n".join(lines) + "\n", encoding="utf-8")
    refused = sum(len(json.loads(line)["refused"]) for line in lines)
    print(f"{len(lines)} rooms, {refused} refused events")
    return 0


def resolved(rezzy, path, *extra):
    """The state rezzy prints, or its error."""
    command = [rezzy, "-i", path, "-f", "resolve-state", "-q", *extra]
    done = subprocess.run(command, capture_output=True, text=True, check=False)
    try:
        rows = json.loads(done.stdout)["resolved_state"]
    except (ValueError, KeyError):
        return done.stderr[-300:]
    return sorted([row["type"], row["state_key"], row["event_id"]] for row in rows)


def compare_one(job):
    """Count right and wrong answers for one room."""
    rezzy, line = job
    room, count, wrong = json.loads(line), Counter(), []
    with tempfile.TemporaryDirectory() as folder:
        path = Path(folder) / "room.jsonl"
        path.write_text("".join(json.dumps(event) + "\n" for event in room["events"]))
        questions = [("at the heads", [], room["end"])]
        for i, state in room["before"].items():
            questions.append(("before a merge", ["--at", i], state))
        for name, extra, want in questions:
            for mode in ([], ["--exact"]):
                right = resolved(rezzy, str(path), *extra, *mode) == want
                label = mode[0] if mode else "default"
                count[int(room["version"]), name, label, right] += 1
                if not right:
                    wrong.append([room["version"], room["seed"], *extra, *mode])
    return count, wrong


def compare(args):
    """Print the totals and the first rooms that differ."""
    lines = args.file.read_text(encoding="utf-8").splitlines()
    with ProcessPoolExecutor(args.jobs) as pool:
        jobs = [(args.rezzy, line) for line in lines]
        results = list(pool.map(compare_one, jobs, chunksize=8))
    total = sum((count for count, _ in results), Counter())
    for version, name, mode in sorted({key[:3] for key in total}):
        right, bad = (total[version, name, mode, ok] for ok in (True, False))
        print(f"v{version:<3} {name:15} {mode:8} {right:6} right {bad:5} wrong")
    wrong = [entry for _, entries in results for entry in entries]
    for entry in wrong[:10]:
        print("differs:", *entry)
    return int(bool(wrong))


def main():
    """Parse the command line."""
    parser = argparse.ArgumentParser(description=__doc__.split("\n", maxsplit=1)[0])
    parser.add_argument("--jobs", type=int, default=4)
    commands = parser.add_subparsers(required=True)
    make = commands.add_parser("generate", help="write random rooms (needs Synapse)")
    make.add_argument("file", type=Path)
    make.add_argument("--versions", default=VERSIONS)
    make.add_argument("--rooms", type=int, default=100, help="rooms per version")
    make.add_argument("--start", type=int, default=0, help="first seed")
    make.add_argument("--size", type=int, default=26, help="events per room")
    make.add_argument(
        "--refusals", type=float, default=0.25, help="share of events not vetted first"
    )
    make.set_defaults(run=generate)
    check = commands.add_parser("compare", help="compare rezzy with the saved states")
    check.add_argument("file", type=Path)
    check.add_argument("--rezzy", default="target/release/rezzy")
    check.set_defaults(run=compare)
    args = parser.parse_args()
    return args.run(args)


if __name__ == "__main__":
    sys.exit(main())
