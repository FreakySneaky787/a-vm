// SPDX-License-Identifier: Apache-2.0
import { expect, test } from "vitest";
import { excerptFile, firstFrame, frameBetween, movedFrame, nameIssue, pictureName, placesText, relativeTo, type Frame } from "./cut";

const SIZE = { width: 200, height: 100 };

test("a_frame_holds_both_ends_of_the_drag_and_stays_in_the_picture", () => {
  expect(frameBetween({ x: 10, y: 20 }, { x: 19, y: 24 }, SIZE)).toEqual({ x: 10, y: 20, width: 10, height: 5 });
  // Up and to the left.
  expect(frameBetween({ x: 19, y: 24 }, { x: 10, y: 20 }, SIZE)).toEqual({ x: 10, y: 20, width: 10, height: 5 });
  // Over the edges.
  expect(frameBetween({ x: 190, y: 90 }, { x: 500, y: 300 }, SIZE)).toEqual({ x: 190, y: 90, width: 10, height: 10 });
  expect(frameBetween({ x: 5, y: 5 }, { x: -40, y: -1 }, SIZE)).toEqual({ x: 0, y: 0, width: 6, height: 6 });
  // Between two pixels of the page.
  expect(frameBetween({ x: 10.7, y: 20.2 }, { x: 12.1, y: 20.9 }, SIZE)).toEqual({ x: 10, y: 20, width: 3, height: 1 });
});

test("the_arrow_keys_move_a_frame_and_with_shift_change_its_size", () => {
  const frame: Frame = { x: 10, y: 20, width: 30, height: 8 };
  expect(movedFrame(frame, "ArrowRight", false, SIZE)).toEqual({ ...frame, x: 11 });
  expect(movedFrame(frame, "ArrowUp", false, SIZE)).toEqual({ ...frame, y: 19 });
  expect(movedFrame(frame, "ArrowRight", true, SIZE)).toEqual({ ...frame, width: 31 });
  expect(movedFrame(frame, "ArrowUp", true, SIZE)).toEqual({ ...frame, height: 7 });
  expect(movedFrame(frame, "Enter", false, SIZE)).toBeNull();
  // At the edges nothing goes out, and nothing gets empty.
  const corner: Frame = { x: 0, y: 92, width: 200, height: 8 };
  for (const key of ["ArrowLeft", "ArrowRight", "ArrowDown"]) expect(movedFrame(corner, key, false, SIZE), key).toEqual(corner);
  for (const key of ["ArrowRight", "ArrowDown"]) expect(movedFrame(corner, key, true, SIZE), key).toEqual(corner);
  const dot: Frame = { x: 3, y: 3, width: 1, height: 1 };
  for (const key of ["ArrowLeft", "ArrowUp"]) expect(movedFrame(dot, key, true, SIZE), key).toEqual(dot);
});

test("the_first_frame_is_where_one_looks", () => {
  expect(firstFrame({ x: 40, y: 30 }, SIZE)).toEqual({ x: 40, y: 30, width: 64, height: 32 });
  expect(firstFrame({ x: 190, y: 95.5 }, SIZE)).toEqual({ x: 136, y: 68, width: 64, height: 32 });
  expect(firstFrame({ x: 5, y: 5 }, { width: 20, height: 10 })).toEqual({ x: 0, y: 0, width: 20, height: 10 });
});

test("the_places_say_what_a_click_needs", () => {
  expect(placesText(1, true)).toBe("in one place");
  expect(placesText(2, true)).toBe("in 2 places: a click needs a larger excerpt");
  expect(placesText(2, false)).toBe("in 2 places");
  expect(placesText(100, false)).toBe("in 100 places or more");
  expect(placesText(undefined, true)).toBe("A-VM could not count the places in time");
});

test("a_name_is_one_file_in_the_folder", () => {
  for (const good of ["add", "buy milk", "Übersicht-2", "a.b"]) expect(nameIssue(good), good).toBeNull();
  for (const bad of ["a/b", "a\\b", "..", ".", "a:b", "what?", "a*", 'a"b', "a|b", "<a>", "tab\tb", "end.", " a", "con", "NUL", "com1.x"]) expect(nameIssue(bad), bad).toBeTruthy();
  // Nothing typed yet is no mistake.
  expect(nameIssue("")).toBeNull();
});

test("a_path_starts_in_the_folder_of_the_suite", () => {
  expect(relativeTo("C:\\s", "C:\\s\\pictures\\a.png")).toBe("pictures/a.png");
  expect(relativeTo("C:\\S\\", "c:\\s\\a.png")).toBe("a.png");
  expect(relativeTo("/home/u/s", "/home/u/s/p/a.png")).toBe("p/a.png");
  // Elsewhere it stays as it is, and Linux knows upper case.
  expect(relativeTo("C:\\s", "C:\\sun\\a.png")).toBe("C:\\sun\\a.png");
  expect(relativeTo("/home/u/s", "/home/u/S/a.png")).toBe("/home/u/S/a.png");
  expect(relativeTo(undefined, "C:\\s\\a.png")).toBe("C:\\s\\a.png");
  // The folder of `C:\\suite.yaml`.
  expect(relativeTo("C:", "C:\\pictures\\a.png")).toBe("pictures/a.png");
});

test("an_excerpt_goes_into_a_folder_next_to_the_suite", () => {
  expect(excerptFile("C:\\s", "add")).toBe("C:\\s\\pictures\\add.png");
  expect(excerptFile("C:", "add")).toBe("C:\\pictures\\add.png");
  expect(excerptFile("/home/u/s", "add")).toBe("/home/u/s/pictures/add.png");
});

test("the_name_of_a_picture_is_offered_again", () => {
  expect(pictureName("pictures/add.png")).toBe("add");
  expect(pictureName("C:\\s\\pictures\\Buy milk.PNG")).toBe("Buy milk");
  expect(pictureName("")).toBe("");
});

test("ctrl_moves_in_larger_steps", () => {
  const size = { width: 200, height: 100 };
  const frame = { x: 5, y: 5, width: 20, height: 20 };
  expect(movedFrame(frame, "ArrowRight", false, size, 10)).toEqual({ ...frame, x: 15 });
  expect(movedFrame(frame, "ArrowUp", false, size, 10)).toEqual({ ...frame, y: 0 });
  expect(movedFrame(frame, "ArrowDown", true, size, 10)).toEqual({ ...frame, height: 30 });
});
