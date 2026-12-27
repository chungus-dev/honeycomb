export function SessionDiagram() {
  return (
    <figure
      className="diagram"
      aria-label="A staged session. The client can read the build and input, and write to data."
    >
      <svg
        viewBox="0 0 640 220"
        role="img"
        aria-label="A client inside an AppContainer, with read-only files and writable data"
      >
        <defs>
          <linearGradient id="glass" x2="1" y2="1">
            <stop stopColor="currentColor" stopOpacity=".32" />
            <stop offset="1" stopColor="currentColor" stopOpacity=".03" />
          </linearGradient>
          <linearGradient id="top" x1="0" x2="1" y2="1">
            <stop stopColor="#e4d6ff" />
            <stop offset="1" stopColor="#a37bf4" />
          </linearGradient>
          <g id="cell" strokeLinejoin="round" strokeWidth="1.2">
            <path
              d="M-25 -7 0 7 25 -7V10L0 24-25 10Z"
              fill="#7543d7"
              stroke="#bc99ff"
            />
            <path d="M0 7V24L25 10V-7Z" fill="#5626ae" stroke="#b48bff" />
            <path
              d="M-25 -7 0 -21 25 -7 0 7Z"
              fill="url(#top)"
              stroke="#eee4ff"
            />
          </g>
          <path
            id="plane"
            d="M-107 -2 -54 -32H54L107 -2Q111 0 107 2L54 32H-54L-107 2Q-111 0-107-2Z"
          />
        </defs>
        <g
          transform="translate(320 110)"
          stroke="currentColor"
          strokeLinejoin="round"
        >
          <g fill="url(#glass)">
            <use href="#plane" y="52" />
            <use href="#plane" y="43" />
            <use href="#plane" y="34" />
          </g>
          <path
            d="M-54 66V-18M54 66V-18M-109 34V-50M109 34V-50M0-50V-91"
            strokeDasharray="3 4"
            opacity=".65"
          />
          <use href="#cell" x="-29" y="-2" />
          <use href="#cell" x="29" y="-2" />
          <use href="#cell" y="15" />
          <use href="#plane" y="-50" fill="url(#glass)" />
          <use href="#plane" y="-57" fill="url(#glass)" />
          <path
            d="M-63 -57 0 -22 63 -57M-63 -57 0 -89 63 -57"
            strokeDasharray="3 4"
            fill="none"
            opacity=".65"
          />
          <g fill="none">
            <path d="M-80 -41 -106 -58H-245M59 1 101 -20H235M-78 48 -110 65H-245" />
          </g>
          {[
            [-80, -41],
            [59, 1],
            [-78, 48],
          ].map(([x, y]) => (
            <circle key={x} cx={x} cy={y} r="3" fill="currentColor" />
          ))}
        </g>
        <g className="diagram-label">
          <text x="75" y="42">
            Build &amp; input
          </text>
          <text x="440" y="80">
            Client
          </text>
          <text x="75" y="165">
            Data
          </text>
        </g>
        <g className="diagram-note">
          <text x="75" y="72">
            Read only
          </text>
          <text x="440" y="110">
            AppContainer
          </text>
          <text x="75" y="195">
            Writable
          </text>
        </g>
      </svg>
    </figure>
  );
}
