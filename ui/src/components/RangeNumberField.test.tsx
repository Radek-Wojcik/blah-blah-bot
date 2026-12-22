import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { parseFormNumber, RangeNumberField } from "./RangeNumberField";

(globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true;

let host: HTMLDivElement;
let root: Root;

beforeEach(() => {
  host = document.createElement("div");
  document.body.append(host);
  root = createRoot(host);
});

afterEach(() => {
  act(() => root.unmount());
  host.remove();
});

describe("parseFormNumber", () => {
  it("treats an empty or non-numeric field as NaN, never as 0", () => {
    expect(Number.isNaN(parseFormNumber(""))).toBe(true);
    expect(Number.isNaN(parseFormNumber("   "))).toBe(true);
    expect(Number.isNaN(parseFormNumber("abc"))).toBe(true);
    expect(parseFormNumber(" 12 ")).toBe(12);
    expect(parseFormNumber("0")).toBe(0);
  });
});

describe("RangeNumberField", () => {
  it("shows the number and the slider together, and says so for an empty field", async () => {
    const onChange = vi.fn();
    const field = (value: string) => (
      <RangeNumberField
        id="idle"
        label="Wait for idle (seconds)"
        unit="s"
        min={0}
        max={3600}
        value={value}
        onChange={onChange}
      />
    );
    await act(async () => {
      root.render(field("45"));
    });
    const slider = host.querySelector<HTMLInputElement>('input[type="range"]')!;
    const number = host.querySelector<HTMLInputElement>('input[type="number"]')!;
    expect(slider.value).toBe("45");
    expect(number.value).toBe("45");
    expect(slider.getAttribute("aria-valuetext")).toBe("45 s");
    expect(host.querySelector(".range-number-unit")?.getAttribute("aria-hidden")).toBe("true");

    await act(async () => {
      root.render(field(""));
    });
    expect(slider.value).toBe("0");
    expect(slider.getAttribute("aria-valuetext")).toBe("no value");
    expect(number.value).toBe("");
    expect(host.querySelector(".range-number-value")).toBeNull();
  });

  it("uses a 0-60 slider range while allowing larger numeric input and shows the value in the label row", async () => {
    const onChange = vi.fn();
    const field = (value: string) => (
      <RangeNumberField
        id="idle"
        label="Wait for idle (seconds)"
        unit="s"
        min={0}
        sliderMax={60}
        max={3600}
        step={1}
        value={value}
        onChange={onChange}
      />
    );
    await act(async () => {
      root.render(field("10"));
    });
    const slider = host.querySelector<HTMLInputElement>('input[type="range"]')!;
    const number = host.querySelector<HTMLInputElement>('input[type="number"]')!;
    expect(slider.min).toBe("0");
    expect(slider.max).toBe("60");
    expect(slider.step).toBe("1");
    expect(slider.value).toBe("10");
    expect(number.value).toBe("10");
    expect(host.querySelector(".range-number-value")?.textContent).toBe("10 s");
    expect(host.querySelector("label")?.textContent).toBe("Wait for idle (seconds)");

    await act(async () => {
      root.render(field("120"));
    });
    expect(slider.value).toBe("60");
    expect(slider.getAttribute("aria-valuetext")).toBe("120 s");
    expect(number.value).toBe("120");
    expect(host.querySelector(".range-number-value")?.textContent).toBe("120 s");

    // Typing a value above sliderMax into the number input calls onChange with that value.
    const setValue = Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, "value")!.set!;
    await act(async () => {
      setValue.call(number, "180");
      number.dispatchEvent(new Event("input", { bubbles: true }));
    });
    expect(onChange).toHaveBeenCalledWith("180");

    // Moving the slider back down from the clamped max calls onChange with the slider value.
    await act(async () => {
      setValue.call(slider, "30");
      slider.dispatchEvent(new Event("input", { bubbles: true }));
    });
    expect(onChange).toHaveBeenCalledWith("30");
  });

  it("never sets slider max below slider min", async () => {
    const onChange = vi.fn();
    await act(async () => {
      root.render(
        <RangeNumberField
          id="high-min"
          label="High minimum"
          min={200}
          value="250"
          onChange={onChange}
        />,
      );
    });
    const slider = host.querySelector<HTMLInputElement>('input[type="range"]')!;
    expect(Number(slider.min)).toBe(200);
    expect(Number(slider.max)).toBeGreaterThanOrEqual(Number(slider.min));

    await act(async () => {
      root.render(
        <RangeNumberField
          id="bad-bounds"
          label="Inverted bounds"
          min={50}
          sliderMax={10}
          value="50"
          onChange={onChange}
        />,
      );
    });
    expect(Number(slider.min)).toBe(50);
    expect(Number(slider.max)).toBe(50);
  });
});
