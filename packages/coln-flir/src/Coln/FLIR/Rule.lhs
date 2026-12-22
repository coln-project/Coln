\ignore{
\begin{code}
module Coln.FLIR.Rule where

import Coln.FLIR.ValType
import Coln.FLIR.Prop

import SExp.Datum
import SExp.Deserialize
\end{code}
}

\emph{Rules} are how rows in view tables and union tables are produced. They may superficially seem similar to \emph{laws}, but they have a different semantic meaning; a \emph{law} (\S\ref{sec:laws}) constrains how rows may be inserted by the user into the ground tables and cons tables, while rules are used by the database engine itself to insert things into view tables and union tables.

A \defcase{rule} consists of a \defcase{context}, which gives types to a list of variables, an \defcase{antecedent}, which determines the conditions under which the rule may be applied, and a \defcase{consequent}, which determines how a row should be inserted into a view or union table under the assumption of a tuple of variables that matches the antecedent.

\begin{code}
data Rule = Rule
  {  context     ::  Bindings
  ,  antecedent  ::  Conjunction
  ,  consequent  ::  Atom
  }
  deriving (Eq, Show)
\end{code}

\noindent Rules are serialized using |SerializeMany| because the data produced is put into the @...@ in a @(rule <name> ...)@ top-level declaration.

\begin{code}
instance SerializeMany Rule where
  serMany r = do
    let e = bindingsToEnv r.context
    [ser r.context, serIn e r.antecedent, serIn e r.consequent]
\end{code}

\ignore{
\begin{code}
instance DeserializeMany Rule where
  deserMany = \case
    [c, a, k] -> do
      ctx <- deser c
      let e = bindingsToEnv ctx
      Rule ctx <$> deserIn e a <*> deserIn e k
    xs -> wrongLength Nothing "elements in a rule declaration" 3 xs
\end{code}
}
