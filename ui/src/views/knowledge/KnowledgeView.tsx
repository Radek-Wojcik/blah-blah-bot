/** The knowledge base of a project: its folders, scan and summary. */
export function KnowledgeView({ cycleId }: { cycleId: string }) {
  return (
    <div className="panel">
      <div className="panel-body">
        <h2>Knowledge</h2>
        <p>The knowledge base of {cycleId} is not available yet.</p>
      </div>
    </div>
  );
}
