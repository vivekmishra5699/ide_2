// The app: loads data and draws a cursor.
import { fetchData } from "./api.js";

export function start(cursor) {
  const rows = fetchData(users);
  const more = fetchData(orders);
  cursor.move(0, 0);
  // Cursor position is kept between runs.
  return draw(rows, more, cursor);
}

function draw(rows, more, cursor) {
  const cursor_x = cursor.x;
  const cursor_y = cursor.y;
  return rows.length + more.length + cursor_x + cursor_y;
}
