import { useState } from "react";
import { useBackend } from "../backend/useBackend";
import { Button } from "../components/Button";
import { shownKey } from "../lib/shownKey";
import type { ItemRef, ProjectItem, WorkItem } from "../types";
import { useWorkspace } from "../workspaceStore";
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

/** Copies a project item's whole id. Denied, the toast holds the id, so it can be selected and copied by hand. */
export async function copyId(id: string) {
  if (await copyText(id)) useToasts.getState().push(`Copied ${id}.`, "info", undefined, { lifetime: 2500 });
  else useToasts.getState().push(`Couldn't copy the id. It is ${id}.`, "error");
}

/** The peek head's key for a project item: its end, as everywhere, in a button that copies the whole id, so it can be
 * reached by keyboard and is read out whole, not only in a tooltip. */
export function ProjectKey({ item, hint }: { item: ItemRef; hint: string }) {
  return (
    <button type="button" onClick={() => void copyId(item.key)} aria-label={`${shownKey(item)}, copy the id ${item.key}`} title={`${item.key}. Copy. ${hint}`} className="min-w-0 shrink truncate rounded font-mono text-sm font-semibold text-ws-ink2 hover:text-ws-ink">
      {shownKey(item)}
    </button>
  );
}

const NO_REPOS: string[] = [];

/** For a project's draft issue, in place of a comment box: drafts making it an issue in a repository its login watches. */
export function ToIssue({ item }: { item: WorkItem }) {
  const backend = useBackend();
  const repos = useWorkspace((s) => s.connections.find((c) => c.id === item.item.connectionId)?.repos) ?? NO_REPOS;
  const [picked, setPicked] = useState("");
  const [note, setNote] = useState<string | null>(null);
  const repo = repos.includes(picked) ? picked : (repos[0] ?? "");
  if (!repos.length) return <p className="m-0 text-sm text-ws-ink3">A draft issue has no comments. To make it an issue, watch its repository on GitHub in Settings.</p>;
  const draft = async () => {
    try {
      await backend!.proposalsCreate({ type: "convert", item: item.item, repo });
      await useWorkspace.getState().refreshProposals();
      setNote(`Drafted: make it an issue in ${repo}.`);
    } catch (e) {
      setNote(e instanceof Error ? e.message : String(e));
    }
  };
  return (
    <div className="flex flex-wrap items-center gap-2 text-sm text-ws-ink2">
      <label className="flex items-center gap-1.5">
        Make it an issue in
        <select aria-label="Repository" value={repo} onChange={(e) => setPicked(e.target.value)} className="rounded-md border border-ws-sep2 bg-ws-win px-1.5 py-0.5 font-semibold text-ws-ink">
          {repos.map((r) => (
            <option key={r} value={r}>
              {r}
            </option>
          ))}
        </select>
      </label>
      <Button variant="plain" disabled={!backend} onClick={() => void draft()}>
        Draft it
      </Button>
      {note && <span role="status">{note}</span>}
    </div>
  );
}
