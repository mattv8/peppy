import { peppyCopy } from "../generated/peppyCopy";
import { GROUP_NAME_MAX_LENGTH } from "./groupName";

type GroupNameFieldProps = {
  value: string;
  /** Raw input. Normalize with `normalizeGroupName` when the draft is saved or sent. */
  onChange(value: string): void;
  recipientCount: number;
  rcsLinked: boolean;
};

/**
 * Optional group name for a new conversation with two or more recipients. Renders nothing for a
 * one-to-one draft. The pill identifies the group route.
 */
export function GroupNameField({ value, onChange, recipientCount, rcsLinked }: GroupNameFieldProps) {
  if (recipientCount < 2) return null;
  const label = peppyCopy.group_name_label;
  return <>
    <label id="new-group-name-row" className="recipient-group-name">
      <span aria-hidden="true">{peppyCopy.group_name_row_label}</span>
      <input id="new-group-name" type="text" maxLength={GROUP_NAME_MAX_LENGTH} aria-label={label} placeholder={label} autoComplete="off" aria-describedby="new-group-kind" value={value} onChange={(event) => onChange(event.currentTarget.value)} />
      <span id="new-group-kind" className="recipient-group-tag" data-recipient-group>{rcsLinked ? peppyCopy.group_tag_group : peppyCopy.group_tag_mms}</span>
    </label>
  </>;
}
