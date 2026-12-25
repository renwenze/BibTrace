import React from "react";

export const BibTraceMark: React.FC<{ className?: string }> = ({
  className = "w-7 h-5",
}) => (
  <svg
    viewBox="160 250 704 500"
    className={className}
    aria-label="BibTrace Logo"
  >
    <path
      d="M 248 522 A 272 272 0 0 1 446 324"
      fill="none"
      stroke="currentColor"
      strokeWidth="38"
      strokeLinecap="round"
    />
    <path
      d="M 578 324 A 272 272 0 0 1 776 522"
      fill="none"
      stroke="currentColor"
      strokeWidth="38"
      strokeLinecap="round"
    />
    <line
      x1="222"
      y1="392"
      x2="222"
      y2="588"
      stroke="currentColor"
      strokeWidth="68"
      strokeLinecap="butt"
    />
    <circle
      cx="324"
      cy="588"
      r="102"
      fill="none"
      stroke="currentColor"
      strokeWidth="68"
    />
    <line
      x1="512"
      y1="436"
      x2="512"
      y2="724"
      stroke="currentColor"
      strokeWidth="68"
      strokeLinecap="butt"
    />
    <line
      x1="598"
      y1="392"
      x2="598"
      y2="588"
      stroke="currentColor"
      strokeWidth="68"
      strokeLinecap="butt"
    />
    <circle
      cx="700"
      cy="588"
      r="102"
      fill="none"
      stroke="currentColor"
      strokeWidth="68"
    />
    <circle cx="512" cy="316" r="46" fill="#E11D48" />
  </svg>
);
