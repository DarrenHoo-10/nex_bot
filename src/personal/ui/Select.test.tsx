// @vitest-environment happy-dom
import { act, createRef } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, expect, it, vi } from "vitest";
import { Select } from "./Select";
import { chooseOption, setupTestPopovers } from "./select-test-utils";

const options = [
  { value: "a", label: "Alpha" },
  { value: "b", label: "Beta", disabled: true },
  { value: "c", label: "成都" },
  { value: "d", label: "Delta" },
];
let root: Root, host: HTMLDivElement;
beforeEach(() => {
  vi.stubGlobal("IS_REACT_ACT_ENVIRONMENT", true);
  setupTestPopovers();
  host = document.createElement("div");
  document.body.append(host);
  root = createRoot(host);
});
afterEach(async () => {
  await act(async () => root.unmount());
  host.remove();
  vi.unstubAllGlobals();
});

const trigger = () => host.querySelector<HTMLButtonElement>('[role="combobox"]')!;
const press = (key: string) => act(async () => {
  trigger().dispatchEvent(new KeyboardEvent("keydown", { key, bubbles: true, cancelable: true }));
});
const active = () => document.getElementById(trigger().getAttribute("aria-activedescendant")!)?.textContent;

it("navigates enabled options, jumps by initial and only commits on Enter or Space", async () => {
  await act(async () => root.render(<Select aria-label="城市" options={options} defaultValue="c"/>));
  await press("Enter");
  expect(trigger().getAttribute("aria-expanded")).toBe("true");
  expect(host.querySelector('[role="option"][aria-selected="true"]')?.textContent).toBe("成都");
  expect(active()).toBe("成都");
  await press("ArrowUp");
  expect(active()).toBe("Alpha");
  await press("ArrowDown");
  expect(active()).toBe("成都");
  await press("End");
  expect(active()).toBe("Delta");
  await press("Home");
  expect(active()).toBe("Alpha");
  await press("成");
  expect(active()).toBe("成都");
  await press("d");
  expect(active()).toBe("Delta");
  expect(trigger().textContent).toBe("成都");
  await press(" ");
  expect(trigger().textContent).toBe("Delta");
  expect(trigger().getAttribute("aria-expanded")).toBe("false");
  await press("Home");
  await press("Enter");
  expect(trigger().textContent).toBe("Alpha");
});

it("keeps the trigger associated with its label and dismisses without committing", async () => {
  const ref = createRef<HTMLButtonElement>();
  const onChange = vi.fn();
  await act(async () => root.render(<label className="field">城市<Select ref={ref} options={options} onChange={onChange}/></label>));
  expect(ref.current).toBe(trigger());
  await act(async () => host.querySelector("label")!.click());
  expect(document.activeElement).toBe(trigger());
  expect(trigger().getAttribute("aria-expanded")).toBe("true");
  await press("ArrowDown");
  await press("Escape");
  expect(document.activeElement).toBe(trigger());
  expect(host.querySelector('[role="listbox"]')).toBeNull();
  await press("Enter");
  await press("Tab");
  expect(host.querySelector('[role="listbox"]')).toBeNull();
  await press("Enter");
  await act(async () => { document.body.dispatchEvent(new PointerEvent("pointerdown", { bubbles: true })); });
  expect(trigger().getAttribute("aria-expanded")).toBe("false");
  expect(onChange).not.toHaveBeenCalled();
});

it("submits and resets the named uncontrolled value, omitting disabled fields", async () => {
  await act(async () => root.render(<form>
    <label>城市<Select name="city" defaultValue="c" options={options}/></label>
    <Select name="first" options={options}/>
    <Select name="disabled" options={options} disabled/>
  </form>));
  const form = host.querySelector("form")!;
  expect(Object.fromEntries(new FormData(form))).toEqual({ city: "c", first: "a" });
  await chooseOption(form, "d");
  expect(new FormData(form).get("city")).toBe("d");
  await act(async () => form.reset());
  expect(new FormData(form).get("city")).toBe("c");
});

it("prevents an empty required field from reaching the form submit handler", async () => {
  const submit = vi.fn();
  await act(async () => root.render(<form onSubmit={submit}>
    <Select required name="city" placeholder="请选择" options={options}/>
  </form>));
  const form = host.querySelector("form")!;
  const send = () => act(async () => { form.dispatchEvent(new Event("submit", { bubbles: true, cancelable: true })); });
  expect(trigger().textContent).toBe("请选择");
  await send();
  expect(submit).not.toHaveBeenCalled();
  expect(document.activeElement).toBe(trigger());
  expect(trigger().getAttribute("aria-invalid")).toBe("true");
  await press("Enter");
  await send();
  expect(submit).toHaveBeenCalledTimes(1);
  expect(new FormData(form).get("city")).toBe("a");
});

it("rejects disabled choices and waits for a controlled value before updating the field", async () => {
  const onChange = vi.fn();
  const render = (value: string) => act(async () => root.render(
    <form><Select name="city" aria-label="城市" options={options} value={value} onChange={onChange}/></form>
  ));
  await render("a");
  await chooseOption(host, "b");
  expect(onChange).not.toHaveBeenCalled();
  await act(async () => host.querySelector<HTMLElement>('[role="option"][data-value="c"]')!.click());
  expect(onChange).toHaveBeenCalledExactlyOnceWith("c");
  expect(trigger().textContent).toBe("Alpha");
  await render("c");
  expect(trigger().textContent).toBe("成都");
  expect(new FormData(host.querySelector("form")!).get("city")).toBe("c");
});
