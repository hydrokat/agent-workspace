import { afterEach, describe, expect, it } from "bun:test";
import React from "react";
import { cleanup, render } from "@testing-library/react";
import { useDom } from "../helpers/dom";
import { FactoryDeprecationBanner } from "../../src/components/factory/deprecation-banner";

useDom();

afterEach(() => {
  cleanup();
});

describe("FactoryDeprecationBanner", () => {
  it("says Factory Mode is deprecated and names ./run.sh foundry", () => {
    const { getByRole } = render(<FactoryDeprecationBanner />);
    const note = getByRole("note");
    expect(note.textContent).toContain("Factory Mode is deprecated");
    expect(note.textContent).toContain("./run.sh foundry");
    expect(note.textContent).toContain("keeps working until then");
  });

  it("has a short variant for small screens with the same meaning", () => {
    const { getByRole } = render(<FactoryDeprecationBanner />);
    const short = getByRole("note").querySelector("[data-variant='short']");
    expect(short?.textContent).toContain("Factory Mode is deprecated");
    expect(short?.textContent).toContain("./run.sh foundry");
  });

  it("is not focusable and holds no controls", () => {
    const { getByRole } = render(<FactoryDeprecationBanner />);
    const note = getByRole("note");
    expect(note.getAttribute("tabindex")).toBeNull();
    expect(note.querySelectorAll("button, a, input, [tabindex]").length).toBe(0);
  });
});
