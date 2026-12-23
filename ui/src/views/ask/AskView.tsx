/** Questions to the knowledge base of a project, answered with their sources. */
export function AskView({ cycleId }: { cycleId: string }) {
  return (
    <div className="panel">
      <div className="panel-body">
        <h2>Ask</h2>
        <p>Questions about {cycleId} are not available yet.</p>
      </div>
    </div>
  );
}
