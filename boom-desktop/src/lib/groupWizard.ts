/**
 * groupWizard — pure validity for the NewGroupModal dialog.
 *
 * Extracted from the inline definitions that used to live in
 * NewGroupModal (components/BotGroupManager.tsx): same expressions,
 * same thresholds. Pure and React-free so the rules can be unit-tested
 * without rendering the modal.
 *
 * W2 (Maus UI census): the create flow collapsed from a 4-step wizard
 * (Members → Name → Chief → Review) into ONE dialog, so validity no
 * longer depends on a step — the per-step `canProceed` gate is gone
 * and `canSubmit` is the only gate. The file keeps its historical
 * name; it judges the dialog's state, nothing more.
 *
 * Deliberately NOT covered here (they stay in the component):
 *  - toggle()'s own cap guard and the members header's
 *    "({selected.length}/6)" label — they keep their literal 6;
 *  - the chief-invariant effect (deselecting the chief falls back to
 *    the first selection) — this function only judges the state it is
 *    given, including a transient stale chief;
 *  - the name-error side effect when Create is pressed with an
 *    empty name.
 */

export const GROUP_MIN_MEMBERS = 2;
export const GROUP_MAX_MEMBERS = 6;

export interface GroupWizardValidity {
  membersValid: boolean;
  nameValid: boolean;
  chiefValid: boolean;
  atCap: boolean;
  canSubmit: boolean;
}

export function groupWizardValidity(input: {
  name: string;
  selected: string[]; // bot ids, theo thứ tự chọn
  chiefId: string | null;
}): GroupWizardValidity {
  const membersValid =
    input.selected.length >= GROUP_MIN_MEMBERS &&
    input.selected.length <= GROUP_MAX_MEMBERS;
  const nameValid = input.name.trim().length > 0;
  const chiefValid = input.chiefId !== null && input.selected.includes(input.chiefId);
  return {
    membersValid,
    nameValid,
    chiefValid,
    atCap: input.selected.length >= GROUP_MAX_MEMBERS,
    canSubmit: membersValid && nameValid && chiefValid,
  };
}
