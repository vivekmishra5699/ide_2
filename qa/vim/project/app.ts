// This comment is far too long for one line and the rewrap command should reflow it to the preferred line length while keeping the slashes.
export class Store {
  private items: string[] = [];

  add(name: string, count: number, tag = "x") {
    this.items.push(name + tag);
    return count + 1;
  }

  size(): number {
    return this.items.length;
  }
}

export function total(a: number, b: number): number {
  return a + b;
}

const broken: number = "not a number";

function greet(who: string) {
  console.log("hello " + who);
  return total(1, 2);
}

greet(missingName);
