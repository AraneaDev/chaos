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
// `instrument.rs` writes this file into the audited one, on one line. So it has to stay a
// single expression, a comment has a line of its own, and what is built in is reached through
// `globalThis`, because the audited file can have a `Set` of its own.
globalThis.__chaos ||
  globalThis.Object.defineProperty(globalThis, "__chaos", {
    configurable: true,
    writable: true,
    value: {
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
          this.every.push(this.seen);
          this.seen = new globalThis.Uint8Array(last + 1);
        }
        return this.seen;
      },
      // Notes that the mutants `first` to `last`, which are all at one place, are reached, and
      // tells whether one of them is switched on.
      ask(first, last) {
        const on = this.id >= first && this.id <= last;
        if (this.seen[first] === 0) {
          const ids = this.testing && this.depth === 0 ? this.reached : this.loading;
          for (let id = first; id <= last; id++) {
            ids.add(id);
            this.seen[id] = on ? 2 : 1;
          }
        }
        return on;
      },
      forget() {
        this.seen.fill(0);
        for (const seen of this.every) seen.fill(0);
      },
      begin(token) {
        this.tokens.add(token);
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
        this.reached = new globalThis.Set();
        this.forget();
      },
      // Gives what the test has reached.
      take() {
        this.testing = false;
        this.forget();
        return this.reached;
      },
    },
  }).__chaos
