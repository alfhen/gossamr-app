import type { ProjectItem, WorkItem } from "../types";
import { openOnGithub } from "./githubUi";

const KIND: Record<ProjectItem["content"], string> = { draftIssue: "Draft issue", issue: "Issue", pullRequest: "Pull request", redacted: "Hidden" };

/** The key as shown. A project item's key is its node id, whose start is the same for every item of a project, so
 * the end of it is shown and the whole id goes in the tooltip. */
export const shownKey = (item: WorkItem) => (item.project ? `…${item.item.key.slice(-6)}` : item.item.key);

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
