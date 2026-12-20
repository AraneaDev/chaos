// Tells whether anything has changed in the copy of the project since it was put back.
import { createHash } from "node:crypto";
import { lstatSync, readdirSync, readFileSync, watch } from "node:fs";
import path from "node:path";

// A config or a global setup runs in this process and can change these.
const { Error, Map, Math, Promise, setImmediate } = globalThis;

// What Vite writes while it reads a config, and deletes again. Nothing else reads that.
const OF_VITE = /^\.vite-temp$|\.timestamp-\d+-[0-9a-f]+\.mjs$/;
const SETTINGS = /\.jsonc?$/;
// Linux queues this many changes for a process that does not look, and loses what comes after.
// Node does not tell of that. Others can watch in this process too, so far fewer count as too many.
const QUEUE = "/proc/sys/fs/inotify/max_queued_events";
const PART_OF_QUEUE = 1 / 16;

export class Copy {
  // `watches` is whether the system tells of a change before whoever made it goes on. Linux does.
  // Without that every entry is looked at each time.
  constructor(top, watches = process.platform === "linux") {
    Object.assign(this, { top, watches });
    this.isChanged = false;
    this.hasChangedSettings = false;
    this.watchers = new Map();
    this.heard = 0;
    this.hasLeft = false;
    this.most = watches ? mostHeard() : 0;
    if (watches) this.follow(top);
    this.begin();
  }

  // From now on the copy is as it should be. Gives true when changes since the last time may have
  // been lost. A folder that was put in the place of another can be one of those, and then nothing
  // would tell of a change in there, so all folders are watched anew.
  begin() {
    const hasLost = this.watches && this.heard >= this.most;
    // What is still queued of a folder that went away is not told, so nobody can count it.
    if (this.watches && (hasLost || this.hasLeft)) this.follow(this.top);
    this.heard = 0;
    this.hasLeft = false;
    this.isChanged = false;
    this.hasChangedSettings = false;
    if (!this.watches) this.before = this.look();
    return hasLost;
  }

  // After this, `isChanged` knows of every change up to the call. The system has queued what has
  // happened by then, and Node reads that before it comes to `setImmediate`.
  settle() {
    this.settling ??= (async () => {
      const turn = () => new Promise((ok) => setImmediate(ok));
      await turn();
      await turn();
      this.settling = undefined;
      if (this.isChanged) return;
      if (!this.watches) {
        const now = this.look();
        this.isChanged = now.all !== this.before.all;
        this.hasChangedSettings = now.settings !== this.before.settings;
      } else if (inodeOf(this.top) !== this.inode) {
        // It was moved away, and another one has come in its place.
        this.follow(this.top);
        this.isChanged = this.hasChangedSettings = true;
      }
    })();
    return this.settling;
  }

  // Watches a folder and all that are in it. Links are not followed: what is outside of the copy
  // is not watched, and what is inside is found by its own name.
  follow(folder) {
    this.leave(folder);
    if (folder === this.top) this.inode = inodeOf(folder);
    this.enter(folder);
  }

  enter(folder) {
    try {
      const watcher = watch(folder, { persistent: false }, (_, name) => this.hear(folder, name));
      watcher.on("error", () => this.giveUp());
      this.watchers.set(folder, watcher);
      for (const entry of readdirSync(folder, { withFileTypes: true })) {
        if (entry.isDirectory() && !OF_VITE.test(entry.name)) {
          this.enter(path.join(folder, entry.name));
        }
        if (!this.watches) return;
      }
    } catch (error) {
      // A folder can be gone again, or closed to everybody. Both are changes that were heard.
      if (!["ENOENT", "ENOTDIR", "EACCES"].includes(error.code)) this.giveUp();
    }
  }

  leave(folder) {
    for (const [at, watcher] of this.watchers) {
      if (at !== folder && !at.startsWith(folder + path.sep)) continue;
      watcher.close();
      this.watchers.delete(at);
      this.hasLeft = true;
    }
  }

  // The system has no more watches for this user.
  giveUp() {
    this.leave(this.top);
    this.watches = false;
    this.isChanged = this.hasChangedSettings = true;
  }

  hear(folder, name) {
    this.heard += 1;
    if (OF_VITE.test(name ?? "")) return;
    this.isChanged = true;
    this.hasChangedSettings ||= !name || SETTINGS.test(name);
    const at = name ? path.join(folder, name) : folder;
    // Both `create` and `delete` come as a change of the name.
    if (isFolder(at)) this.follow(at);
    else if (this.watchers.has(at)) this.leave(at);
  }

  // Everything that a change would show in. Only `ctime` cannot be set by a program.
  look() {
    const all = createHash("sha256");
    const settings = createHash("sha256");
    const visit = [this.top];
    while (visit.length > 0) {
      const at = visit.pop();
      try {
        const stat = lstatSync(at, { bigint: true });
        // The time of a folder also changes by what is left out here. Its names are looked at.
        const of = stat.isDirectory() ? [] : [stat.size, stat.ctimeNs];
        const text = [at, stat.dev, stat.ino, stat.mode, ...of, ""].join("\n");
        all.update(text);
        if (SETTINGS.test(at)) settings.update(text);
        if (!stat.isDirectory()) continue;
        for (const name of readdirSync(at)) {
          if (!OF_VITE.test(name)) visit.push(path.join(at, name));
        }
      } catch (error) {
        all.update(`${at}\n${error.code}\n`);
      }
    }
    return { all: all.digest("hex"), settings: settings.digest("hex") };
  }
}

function mostHeard() {
  try {
    return Math.max(1, parseInt(readFileSync(QUEUE, "utf8")) * PART_OF_QUEUE || 1);
  } catch {
    return 1;
  }
}

const inodeOf = (file) => lstatSync(file, { throwIfNoEntry: false })?.ino;

function isFolder(file) {
  try {
    return lstatSync(file).isDirectory();
  } catch {
    return false;
  }
}
