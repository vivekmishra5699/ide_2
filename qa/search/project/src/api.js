export function fetchData(what) {
  return fetch("/api/" + what).then((r) => r.json());
}

export const CURSOR_LIMIT = 10;
