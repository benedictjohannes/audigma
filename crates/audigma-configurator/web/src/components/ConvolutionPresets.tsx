import { useState } from "react";
import { deletePresetEdit, type PinState, type PresetRow, presetRows } from "../lib/convolution";
import { ConvolutionPreview } from "./ConvolutionPreview";
import type { FormProps } from "./Form";
import { Btn } from "./Navbar";
import { control, Tag } from "./ui";

const PIN: Record<
  PinState,
  { text: string; tone: "success" | "warning" | "default"; why: string }
> = {
  pinned: {
    text: "pinned",
    tone: "success",
    why: "Every file is checked against its SHA-256 when the configuration loads.",
  },
  partial: {
    text: "partly pinned",
    tone: "warning",
    why: "Some files carry no SHA-256 pin.",
  },
  unpinned: {
    text: "unpinned",
    tone: "default",
    why: "No SHA-256 pin: the files are not checked.",
  },
};

function PresetItem(p: {
  row: PresetRow;
  selected: boolean;
  edit: FormProps["edit"];
  set: FormProps["set"];
}) {
  const { row } = p;
  const [show, setShow] = useState(false);
  const pin = PIN[row.pin];
  const path = `convolution.presets.${row.name}.description`;
  const commit = (v: string) => {
    const t = v.trim();
    if (t === row.description) return;
    void (t === "" ? p.edit({}, [path]) : p.edit({ [path]: t }, []));
  };
  return (
    <li className="space-y-2 rounded-ant border border-line-soft px-3 py-2">
      <div className="flex flex-wrap items-center gap-2">
        <code className="font-mono font-semibold">{row.name}</code>
        {p.selected && <Tag tone="primary">selected</Tag>}
        <Tag tone={pin.tone} title={pin.why}>
          {pin.text}
        </Tag>
        <span className="mr-auto" />
        <Btn onClick={() => setShow(!show)}>{show ? "Hide response" : "Show response"}</Btn>
        <Btn
          danger
          title={
            p.selected
              ? "Deletes the preset and turns convolution off (convolution.preset is unset)."
              : "Deletes the preset from the draft."
          }
          onClick={() => {
            const e = deletePresetEdit(p.set, row.name);
            void p.edit(e.set, e.unset);
          }}
        >
          Delete
        </Btn>
      </div>
      <div className="flex flex-wrap items-center gap-2">
        <label htmlFor={`conv-desc-${row.name}`} className="text-sm text-muted">
          Description
        </label>
        <input
          id={`conv-desc-${row.name}`}
          key={row.description}
          className={`${control} min-w-0 flex-1`}
          defaultValue={row.description}
          onBlur={(e) => commit(e.target.value)}
          onKeyDown={(e) => e.key === "Enter" && commit(e.currentTarget.value)}
        />
      </div>
      <ul className="font-mono text-sm">
        {row.files.map((f) => (
          <li key={`${f.position}:${f.file}`} className="break-all">
            {f.position !== null && <span className="text-muted">{f.position} → </span>}
            {f.file}
          </li>
        ))}
      </ul>
      {show && <ConvolutionPreview name={row.name} />}
    </li>
  );
}

/** The draft's convolution presets, one row each: the file keys and pins are shown, not edited. */
export function ConvolutionPresets(p: { set: FormProps["set"]; edit: FormProps["edit"] }) {
  const rows = presetRows(p.set);
  const selected = p.set["convolution.preset"];
  return (
    <div className="space-y-2 pt-2">
      <h3 className="font-semibold">
        <code className="font-mono">presets</code>{" "}
        <span className="font-normal text-muted">
          Impulse responses of the draft. Files and pins are set by Import IR… or in the file.
        </span>
      </h3>
      {rows.length === 0 ? (
        <p className="text-sm text-muted">No presets yet. Import an impulse response.</p>
      ) : (
        <ul className="space-y-2">
          {rows.map((row) => (
            <PresetItem
              key={row.name}
              row={row}
              selected={selected === row.name}
              edit={p.edit}
              set={p.set}
            />
          ))}
        </ul>
      )}
    </div>
  );
}
