// Who is on the desktop, where they point, and the line between the pages
// (src/shell/together).
import { afterEach, beforeEach, mock, test } from "node:test";
import assert from "node:assert/strict";
import { Line, type Heard, type Who } from "../src/shell/together/line";
import { deviceName, isHandheld, modelName } from "../src/shell/together/device";
import { labelsOf } from "../src/shell/together/people";
import { SpotFinder, SpotNames, glide, placeIn, type Box } from "../src/shell/together/place";

const who = (p: number, name: string, device = "Mac"): Who => ({ p, page: `p-${p}`, name, device, color: p, visible: true, focus: null, follow: null });

test("a device is called what people call it", () => {
  const ua = (userAgent: string, maxTouchPoints = 0): string => deviceName({ userAgent, maxTouchPoints });
  assert.equal(ua("Mozilla/5.0 (iPhone; CPU iPhone OS 18_0 like Mac OS X)", 5), "iPhone");
  assert.equal(ua("Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7)", 5), "iPad");
  assert.equal(ua("Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7)"), "Mac");
  assert.equal(ua("Mozilla/5.0 (Linux; Android 15; Pixel 9) Mobile", 5), "Pixel 9");
  assert.equal(ua("Mozilla/5.0 (Linux; Android 10; K) Mobile", 5), "Android phone");
  assert.equal(ua("Mozilla/5.0 (Linux; Android 10; K)", 5), "Android tablet");
  assert.equal(ua("Mozilla/5.0 (Linux; Android 15; SM-X910)", 5), "Samsung SM-X910");
  assert.equal(ua("Mozilla/5.0 (Windows NT 10.0; Win64; x64)"), "Windows");
  assert.equal(ua("Mozilla/5.0 (X11; Linux x86_64)"), "Linux");
  assert.equal(ua(""), "Other device");
});

test("what the browser tells when asked makes the name exact", () => {
  const phone = { userAgent: "Mozilla/5.0 (Linux; Android 10; K) Mobile", maxTouchPoints: 5 };
  assert.equal(deviceName(phone, { model: "Infinix X6833B" }), "Infinix X6833B");
  assert.equal(deviceName(phone, { model: "X6833B" }), "Infinix X6833B");
  assert.equal(deviceName(phone, { model: "" }), "Android phone");
  const windows = { userAgent: "Mozilla/5.0 (Windows NT 10.0; Win64; x64)" };
  assert.equal(deviceName(windows, { platformVersion: "15.0.0" }), "Windows 11");
  assert.equal(deviceName(windows, { platformVersion: "10.0.0" }), "Windows 10");
  const mac = { userAgent: "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7)" };
  assert.equal(deviceName(mac, { chip: "ANGLE (Apple, ANGLE Metal Renderer: Apple M2 Pro, Unspecified Version)" }), "Mac (M2 Pro)");
  assert.equal(deviceName(mac, { chip: "Apple GPU" }), "Mac");
  assert.equal(modelName("CPH2451"), "OPPO CPH2451");
  assert.equal(modelName("ASUS_AI2302"), "ASUS AI2302");
  assert.deepEqual(["Infinix X6833B", "iPhone", "Mac (M2)", "Windows 11"].map(isHandheld), [true, true, false, false]);
});

test("two of the same name are told apart, in the order they came", () => {
  const labels = labelsOf([who(7, ""), who(2, "Sari"), who(3, ""), who(9, "Sari")]);
  assert.deepEqual([labels.get(3), labels.get(7), labels.get(2), labels.get(9)], ["Mac", "Mac 2", "Sari", "Sari 2"]);
});

test("a place in a box is the same place in one of another size", () => {
  assert.deepEqual(placeIn({ left: 100, top: 50, width: 400, height: 200 }, [10, 30, 200, 100]), { x: 120, y: 110 });
  // A box without a size there: as far from its corner.
  assert.deepEqual(placeIn({ left: 5, top: 5, width: 0, height: 0 }, [10, 30, 0, 0]), { x: 15, y: 35 });
});

test("a pointer is said by the thing it is over, and found again elsewhere", () => {
  // Two screens with the same elements in other places.
  const element = (box: Box, tag: string, children: unknown[] = []): Element => {
    const el = { localName: tag, classList: [] as string[], children, parentElement: null, isConnected: true, box };
    for (const child of children as Array<{ parentElement: unknown }>) child.parentElement = el;
    return el as unknown as Element;
  };
  const screen = (dx: number, scale: number): { root: Element; button: Element } => {
    const button = element({ left: dx + 20 * scale, top: 40 * scale, width: 100 * scale, height: 20 * scale }, "button");
    return { button, root: element({ left: dx, top: 0, width: 400 * scale, height: 300 * scale }, "div", [element({ left: 0, top: 0, width: 1, height: 1 }, "p"), button]) };
  };
  const boxOf = (el: Element): Box => (el as unknown as { box: Box }).box;
  const [here, there] = [screen(0, 1), screen(500, 2)];
  const at = new SpotNames(boxOf).say("w-1", here.root, here.button, { x: 70, y: 50 });
  assert.equal(at.w, "w-1");
  assert.equal(at.e, "button");
  const finder = new SpotFinder(boxOf);
  assert.deepEqual(finder.spot(at, there.root), { x: 640, y: 100 });
  // A page without the button: the place in the window.
  const bare = element({ left: 0, top: 0, width: 800, height: 600 }, "div");
  assert.deepEqual(new SpotFinder(boxOf).spot(at, bare), { x: 140, y: 100 });
});

test("a pointer glides to its place and gets there", () => {
  let x = 0;
  let steps = 0;
  for (; x !== 100 && steps < 100; steps += 1) x = glide(x, 100, 16);
  assert.equal(x, 100);
  assert.ok(steps > 5 && steps < 40, String(steps));
});

/** A WebSocket the test holds the other end of. */
class Wire extends EventTarget {
  readyState = 1;
  bufferedAmount = 0;
  readonly sent: Array<Record<string, unknown>> = [];
  send(text: string): void {
    this.sent.push(JSON.parse(text) as Record<string, unknown>);
  }
  close(): void {
    if (this.readyState === 3) return;
    this.readyState = 3;
    this.dispatchEvent(new Event("close"));
  }
  says(word: Record<string, unknown>): void {
    this.dispatchEvent(new MessageEvent("message", { data: JSON.stringify(word) }));
  }
}

const HELLO = { t: "hello", you: 1, people: [], v: null, held: [] };

beforeEach(() => {
  mock.timers.enable({ apis: ["setTimeout", "setInterval", "Date"], now: 1_000_000 });
  (globalThis as { window?: unknown }).window = globalThis;
});
afterEach(() => {
  mock.timers.reset();
  delete (globalThis as { window?: unknown }).window;
});

function lineOf(): { line: Line; wires: Wire[]; heard: Heard[]; lost: () => number } {
  const wires: Wire[] = [];
  const heard: Heard[] = [];
  let lost = 0;
  const line = new Line({
    start: () => ({ page: "p-1" }),
    heard: (word) => heard.push(word),
    lost: () => (lost += 1),
    socket: () => {
      const wire = new Wire();
      wires.push(wire);
      return wire as unknown as WebSocket;
    },
  });
  return { line, wires, heard, lost: () => lost };
}

test("a page says who it is, and hears the others once it is let in", () => {
  const { line, wires, heard } = lineOf();
  line.open();
  line.open();
  assert.equal(wires.length, 1);
  const wire = wires[0] as Wire;
  wire.dispatchEvent(new Event("open"));
  assert.deepEqual(wire.sent, [{ t: "start", page: "p-1" }]);
  line.say({ t: "off" });
  wire.says({ t: "gone", p: 4 });
  assert.equal(wire.sent.length, 1, "nothing is said before");
  assert.equal(heard.length, 0);
  wire.says(HELLO);
  assert.ok(line.connected);
  line.say({ t: "off" });
  wire.says({ t: "hi" });
  assert.deepEqual(wire.sent.slice(1), [{ t: "off" }, { t: "hi" }]);
  // A pointer waits for the next one when the line is busy.
  wire.bufferedAmount = 1_000_000;
  line.murmur({ t: "at" });
  assert.equal(wire.sent.length, 3);
});

test("a line that is lost comes back, later each time, and rests after a while", () => {
  const { line, wires, lost } = lineOf();
  line.open();
  (wires[0] as Wire).says(HELLO);
  (wires[0] as Wire).close();
  assert.equal(lost(), 1);
  assert.ok(!line.connected);
  mock.timers.tick(700);
  assert.equal(wires.length, 2);
  // The server is away.
  for (let i = 0; i < 400; i += 1) {
    wires.at(-1)?.close();
    mock.timers.tick(1_000);
  }
  assert.ok(wires.length >= 10 && wires.length <= 14, String(wires.length));
  assert.equal(lost(), 1, "said once");
  // Asked for again, it tries again.
  line.open();
  assert.equal((wires.at(-1) as Wire).readyState, 1);
  // Nothing heard for a minute: the line is dead, whatever the browser says.
  (wires.at(-1) as Wire).says(HELLO);
  const count = wires.length;
  for (let i = 0; i < 75; i += 1) mock.timers.tick(1_000);
  assert.ok(wires.length > count);
  line.close();
  const closed = wires.length;
  mock.timers.tick(100_000);
  assert.equal(wires.length, closed);
});

test("a full room is not asked again at once", () => {
  const { line, wires } = lineOf();
  line.open();
  (wires[0] as Wire).says({ t: "bye", why: "full" });
  (wires[0] as Wire).close();
  mock.timers.tick(30_000);
  assert.equal(wires.length, 1);
  mock.timers.tick(60_000);
  assert.equal(wires.length, 2);
  line.close();
});
