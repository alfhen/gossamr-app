import { useCallback, useEffect, useState } from "react";
import { ModelPicker } from "../components/ModelPicker";
import { Button } from "../components/Button";
import { EFFORTS } from "../lib/models";
import type { ModelChoice, WaveRole } from "../types";
import { useWorkspace } from "../workspaceStore";
import { FIELD } from "./connectionsUi";
import { useModelOptions } from "./useModelOptions";

const withEffort = ({ effort: _effort, ...choice }: ModelChoice, effort: string): ModelChoice => (effort ? { ...choice, effort } : choice);

/** Settings › Wave roles: the login, model and effort each role of a wave runs on, or the wave's own login. */
export function WaveRolesSection() {
  const agents = useModelOptions("agents");
  const backend = agents.backend;
  const [roles, setRoles] = useState<WaveRole[] | null>(null);
  const read = useCallback(async () => {
    if (!backend) return;
    try {
      setRoles(await backend.waveRoles());
    } catch {
      // The rows stay as they were; Connections reports what is wrong with a provider.
    }
  }, [backend]);
  useEffect(() => {
    void read();
    return backend?.onConnectionsChanged(() => void read());
  }, [backend, read]);
  if (!backend || !roles) return null;

  const save = async (role: string, choice: ModelChoice | null) => {
    try {
      setRoles(await backend.waveRolesSet(role, choice));
    } catch (e) {
      useWorkspace.getState().report("Couldn't save the role", e);
      await read();
    }
  };
  const addModel = async (instanceId: string, model: string) => {
    const listed = await backend.providerAddModel(instanceId, model);
    await agents.read();
    return listed;
  };

  return (
    <div className="grid gap-3">
      <p className="m-0 text-ws-ink2">Each role of a wave runs on the wave's own login unless you pick another here. A role whose login is off runs on the wave's own; one that can't run where you put it stops the wave's start, and the wave says which.</p>
      <div data-wave-roles className="grid grid-cols-[136px_minmax(0,1fr)_auto_auto] items-center gap-x-3 gap-y-1.5">
        {roles.map(({ role, choice, problem }) => (
          <div key={role} data-wave-role={role} className="col-span-4 grid grid-cols-subgrid items-center gap-y-1">
            <span className="truncate text-sm font-semibold text-ws-ink2">{role}</span>
            <ModelPicker
              instances={agents.instances}
              models={agents.models}
              value={choice}
              onChange={(next) => void save(role, next)}
              onAddModel={addModel}
              empty="The wave's own login"
              name={`${role} runs on`}
              title={`Choose the login and model ${role} runs on`}
            />
            {choice ? (
              <>
                <select aria-label={`${role} effort`} value={choice.effort ?? ""} onChange={(ev) => void save(role, withEffort(choice, ev.target.value))} className={`${FIELD} !py-0.5 text-xs`}>
                  <option value="">Default effort</option>
                  {EFFORTS.map((effort) => (
                    <option key={effort} value={effort}>
                      {effort}
                    </option>
                  ))}
                </select>
                <Button size="sm" variant="quiet" aria-label={`Put ${role} back on the wave's own login`} onClick={() => void save(role, null)}>
                  Reset
                </Button>
              </>
            ) : (
              <span className="col-span-2" />
            )}
            {problem && (
              <p role="status" className="col-span-3 col-start-2 m-0 text-sm text-ws-warn">
                {problem}
              </p>
            )}
          </div>
        ))}
      </div>
    </div>
  );
}
