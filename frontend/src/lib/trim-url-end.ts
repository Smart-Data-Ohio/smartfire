export function trimUrlEnd(url: string): string {
  const pairs = new Map([
    [")", "("],
    ["]", "["],
    ["}", "{"],
  ]);

  const stack: string[] = [];
  const unmatched = new Set<number>();

  for (const match of url.matchAll(/[()[\]{}]/g)) {
    const bracket = match[0];

    if ("([{".includes(bracket)) {
      stack.push(bracket);
    } else if (stack.at(-1) === pairs.get(bracket)) {
      stack.pop();
    } else {
      unmatched.add(match.index);
    }
  }

  let end = url.length;

  while (end > 0 && (/[.,!?;:']/.test(url.charAt(end - 1)) || unmatched.has(end - 1))) {
    end -= 1;
  }

  return url.slice(0, end);
}
