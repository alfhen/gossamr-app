import { shownKey } from "../lib/shownKey";
import type { ItemRef, ProjectItem } from "../types";
import { copyText } from "./AgentSheet";
import { openOnGithub } from "./githubUi";
import { useToasts } from "./toasts";

const KIND: Record<ProjectItem["content"], string> = { draftIssue: "Draft issue", issue: "Issue", pullRequest: "Pull request", redacted: "Hidden" };

/** What a project item is beside its key: `owner/repo#n` once it has an issue or pull request, then whether it is archived.
 * Where it may shrink, it truncates and names itself in a tooltip. */
export function ProjectTag({ project, className = "shrink-0" }: { project: ProjectItem | undefined; className?: string }) {
  if (!project) return null;
  const text = project.reference ?? KIND[project.content];
  return (
    <span className={`flex min-w-0 items-center gap-1.5 text-sm text-ws-ink3 ${className}`}>
      <span title={text} className="truncate font-mono">{text}</span>
      {project.archived && <span className="shrink-0 text-xs">Archived</span>}
    </span>
  );
}

/** The peek's line about a project item: where it lives on GitHub, its state there, and its other fields. */
export function ProjectFacts({ project }: { project: ProjectItem | undefined }) {
  if (!project) return null;
  const parts = [project.state && `${project.state.charAt(0).toUpperCase()}${project.state.slice(1)} on GitHub`, project.archived && "Archived in the project", ...project.fields.map(([name, value]) => `${name}: ${value}`)].filter(Boolean);
  return (
    <div role="group" aria-label="On GitHub" className="m-0 flex flex-wrap items-center gap-x-3 gap-y-1 text-sm text-ws-ink2">
      <span>{KIND[project.content]}</span>
      {project.reference && (project.url ? <a href={project.url} onClick={(ev) => { ev.preventDefault(); openOnGithub(project.url!); }} className="font-mono text-ws-accent hover:underline">{project.reference}</a> : <span className="font-mono">{project.reference}</span>)}
      {parts.map((part) => (
        <span key={String(part)}>{part}</span>
      ))}
      {project.content === "redacted" && <span>It's in a repository this login can't see.</span>}
    </div>
  );
}

/** The peek head's key for a project item: its end, as everywhere, in a button that copies the whole id, so it can be
 * reached by keyboard and is read out whole, not only in a tooltip. */
export function ProjectKey({ item, hint }: { item: ItemRef; hint: string }) {
  const copy = async () => {
    const copied = await copyText(item.key);
    useToasts.getState().push(copied ? `Copied ${item.key}.` : "Couldn't copy the id.", copied ? "info" : "error", undefined, { lifetime: 2500 });
  };
  return (
    <button type="button" onClick={() => void copy()} aria-label={`Copy the id ${item.key}`} title={`${item.key}. Click to copy. ${hint}`} className="min-w-0 shrink truncate rounded font-mono text-sm font-semibold text-ws-ink2 hover:text-ws-ink">
      {shownKey(item)}
    </button>
  );
}
