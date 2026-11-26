import type { Task } from "./contracts";
export class WorkspaceState {
  selected: string | null = null;
  project = "";
  showCompleted = false;
  select(id: string) { this.selected = id; }
  filter(project: string) { this.project = project; }
  visible(tasks: (Task & {projectId?: string | null})[]) { return tasks.filter(task => !task.archived && (this.showCompleted || task.status !== "completed") && (!this.project || task.projectId === this.project)); }
}
