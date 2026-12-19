// The switches inside the audited file, and the record of which ones were reached.
//
// There is one helper for each global scope. A session that keeps tests in scopes of their
// own puts its helper into each before any project code. The audited file makes one when there
// is none. The file keeps hold of the helper it finds, so change what is in it and never
// replace it.
//
// What is left to the driver: call `start` right before each test and `take` right after it.
// Whatever is reached at another time goes to `loading`: while modules load, in a cycle before
// the audited file has run, and in hooks around a group of tests. A mutant in `loading` has to
// be switched on before the file loads and concerns every test of the test file, so empty
// `loading` before each test file. Work that a test leaves running notes what it reaches in
// the test that runs by then, or in `loading` between tests.
//
// A program or a worker thread that a test starts has a scope of its own. There the file makes
// the helper, which then finds with `CHAOS_MUTANT` what is switched on and where to write down
// what is reached. It can be ended at any moment, so it writes at once.
//
// Tests change what is built in, and then look at it or forget to put it back. So what is
// needed later is held here from the start, and called through `apply`.
//
// `instrument.rs` writes this file into the audited one, on one line. So it has to stay a
// single expression, a comment has a line of its own, and what is built in is reached through
// `globalThis`, because the audited file can have a `Set` of its own.
globalThis.__chaos ||
  globalThis.Object.defineProperty(globalThis, "__chaos", {
    configurable: true,
    writable: true,
    value: {
      apply: globalThis.Reflect.apply,
      add: globalThis.Set.prototype.add,
      fill: globalThis.Uint8Array.prototype.fill,
      Set: globalThis.Set,
      Numbers: globalThis.Uint8Array,
      // The mutant that is switched on, 0 for none. Set `active` to change it.
      id: 0,
      // Ids reached by the test that runs, and ids reached at any other time.
      reached: new globalThis.Set(),
      loading: new globalThis.Set(),
      testing: false,
      // One token for every version of the audited file that was loaded.
      tokens: new globalThis.Set(),
      // More than 0 while the audited file loads, which a test can make it do. A file that
      // throws never gets to its end, so `start` sets this back.
      depth: 0,
      // For every id 1 when it is noted and not switched on, which the file looks up by itself
      // before it asks, 2 when it is noted at the place that is switched on, and else 0.
      seen: new globalThis.Uint8Array(1024),
      // With the ones that were too short for a file that came later.
      every: [],
      // Whether the place of the mutant was reached while that was switched on.
      met: false,
      // What gets a line of text for that, and in another process also for all that is reached.
      tell: undefined,
      told: false,
      get active() {
        return this.id;
      },
      set active(id) {
        this.id = id;
        this.forget();
      },
      // Gives the numbers above, with room for this id.
      room(last) {
        if (last >= this.seen.length) {
          this.every[this.every.length] = this.seen;
          this.seen = new this.Numbers(last + 1);
        }
        return this.seen;
      },
      // Notes that the mutants `first` to `last`, which are all at one place, are reached, and
      // tells whether one of them is switched on.
      ask(first, last) {
        const on = this.id >= first && this.id <= last;
        if (on && !this.met) {
          this.met = true;
          this.tell?.("met");
        }
        if (this.seen[first] === 0) {
          const ids = this.testing && this.depth === 0 ? this.reached : this.loading;
          for (let id = first; id <= last; id++) {
            this.apply(this.add, ids, [id]);
            this.seen[id] = on ? 2 : 1;
          }
          if (this.told) this.tell(first + " " + last);
        }
        return on;
      },
      forget() {
        this.apply(this.fill, this.seen, [0]);
        for (let at = 0; at < this.every.length; at++) {
          this.apply(this.fill, this.every[at], [0]);
        }
      },
      begin(token) {
        this.apply(this.add, this.tokens, [token]);
        if (this.told) this.tell("token " + token);
        this.depth++;
        this.forget();
      },
      end() {
        if (this.depth > 0) this.depth--;
        this.forget();
      },
      start() {
        this.testing = true;
        this.depth = 0;
        this.reached = new this.Set();
        this.forget();
      },
      // Gives what the test has reached.
      take() {
        this.testing = false;
        this.forget();
        return this.reached;
      },
      // Switches on what is on now, in what a test has started. `CHAOS_MUTANT` is a file with,
      // on a line each, the id and the file to write down in what is reached. The other lines are
      // there while tests run: the process of vitest that runs them, when it began, and the first
      // two for what was started before that, by a global setup or an earlier test.
      join() {
        const process = globalThis.process;
        const now = process?.env?.CHAOS_MUTANT;
        const fs = now && process.getBuiltinModule?.("fs");
        if (!fs) return this;
        const write = fs.writeSync;
        let file;
        try {
          const lines = fs.readFileSync(now, "utf8").split("\n");
          const isOld =
            lines[3] && process.pid != lines[2] && globalThis.performance.timeOrigin < lines[3];
          this.id = globalThis.Number(lines[isOld ? 4 : 0]);
          file = fs.openSync(lines[isOld ? 5 : 1], "a");
        } catch {
          return this;
        }
        this.told = true;
        this.tell = (line) => {
          try {
            write(file, line + "\n");
          } catch {}
        };
        return this;
      },
    },
  }).__chaos.join()
