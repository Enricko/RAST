// Full screen's keyboard lock in a real browser: Chrome takes the whole list
// (one unknown key name would refuse it all, and copy and paste with it).
import { LOCKED_KEYS } from "../../src/core/fullscreen";
import { check, finish } from "./harness";

type Keyboard = { lock(codes?: string[]): Promise<void>; unlock(): void };
const keyboard = (navigator as Navigator & { keyboard?: Keyboard }).keyboard;

async function refused(codes: string[]): Promise<string> {
  try {
    const late = new Promise<never>((_, reject) => setTimeout(() => reject(new Error("no answer")), 1000));
    await Promise.race([keyboard?.lock(codes), late]);
    return "";
  } catch (error) {
    return error instanceof Error ? error.name : String(error);
  } finally {
    keyboard?.unlock();
  }
}

async function main(): Promise<void> {
  check("this browser offers the keyboard lock", Boolean(keyboard));
  check("an unknown key name is refused", (await refused(["NotAKey"])) === "InvalidAccessError");
  const answer = await refused([...LOCKED_KEYS]);
  check("every key full screen locks is one the browser knows", answer === "", answer);
}

void main()
  .catch((error) => check("the test ran", false, error instanceof Error ? error.stack : error))
  .finally(finish);
