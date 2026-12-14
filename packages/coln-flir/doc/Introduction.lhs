FLIR stands for ``First-order Logic Intermediate Representation.'' A FLIR program is a low-level, logical description for a database schema along with associated queries and mutations.

\subsection{Broader context}

FLIR is part of an overall project (the Coln project) to create a next-generation database which aims to improve on current databases in several dimensions.

\begin{enumerate}
  \item \textbf{Complexity of validity conditions.} A Coln schema has highly intricate validity conditions, involving mutually recursive syntax tree data structures and predicates over them. A relatively short Coln schema might produce FLIR with thousands of tables and laws via the use of modularity.
  \item \textbf{Well-behaved semantics.} Coln is designed in tandem with its denotational semantics, which are a fresh take on the relational model drawing from the literature on categorical logic for arithmetic universes.
  \item \textbf{Incrementality.} As part of the semantics, we can carve out in a principled way classes of queries which are appropriate for incrementality, and we implement these queries so that their result set may update incrementally with respect to database updates. Such functionality is crucial for database updates not to incur expensive re-validation of all laws from scratch.
  \item \textbf{Concurrency and version control.} Also as part of the semantics, we have a principled description of how databases change over time, and how to merge different changes and mathematically describe merge conflicts. This is instantiated in the implementation as a distributed version control system.
\end{enumerate}

\subsection{Design principles}

The following principles should be kept in mind for both creating and understanding the design of FLIR.

\subsubsection{Semantics}

\begin{enumerate}
  \item \textbf{Well-defined.} The specification of FLIR should provide sufficient detail to determine whether an implementation correctly validates databases, answers queries, and handles mutations. 
  \item \textbf{Mechanically sympathetic.} The primitives of FLIR should be designed with a consciousness towards what kind of operations can be implemented efficiently on modern hardware.
  \item \textbf{Declarative.} It should be possible to interpret FLIR in a variety of different operational semantics; the design should not privilege one operational semantics over another.
  \item \textbf{Standalone.} While the Coln compiler should produce valid FLIR as long as the input language typechecks, the validity of FLIR should be independently checkable, and definable without reference to the input language to the compiler.
  \item \textbf{Informed by category theory, not dependent on it.} The formal structure of FLIR should not require understanding of category theory to grasp. At some point, we may write proofs about FLIR that involve category theory, but any key definitions or results should be explainable in elementary terms.
\end{enumerate}

\subsubsection{Language}

\begin{enumerate}
  \item \textbf{Mechanical sympathy.} FLIR should be easy for a machine to parse, easy to validate, and easy to produce.
  \item \textbf{Clarity.} While most of the time FLIR is produced and consumed by machines, it should be relatively easy to read for a human as well. While in a typical language, there may be a tradeoff between ease of writing and ease of reading, as we do not expect humans to be writing FLIR, we can prioritize ease of reading.
\end{enumerate}

\subsection{About the specification}

This specification is written in literate Haskell, and the code in this specification is actually used by the Coln compiler. In this way, we can make sure that the specification and the implementation never diverge; they are one and the same. Moreover, it is convenient to be able to describe parts of the specification in actual code, rather than pseudocode, especially because then the typechecker can catch typos.
