\ignore{
\begin{code}
module Coln.FLIR.Law where

import Coln.FLIR.ValType
import Coln.FLIR.Prop

import SExp.Datum
\end{code}
}

\emph{Laws} determine the validity of the content of ground and cons tables. See \S\ref{sec:rules} for the difference between laws and rules.

A \defcase{law} consists of a \emph{variant}, and then a context, antecedent, and consequent. The \defcase{variant} of a law determines when a law is allowed to be broken; \defcase{enforced} laws are \emph{never} allowed to be broken, while \defcase{monitored} laws may be broken at certain points in the process of constructing a database.

Unlike a rule, the consequent of a law is an arbitrary proposition, not just an atom. A law holds in a database if all instantiations of its context which satisfy its antecedent also satisfy its consequent.

\begin{code}
data Law = Law
  {  variant     ::  LawVariant
  ,  context     ::  Bindings
  ,  antecedent  ::  Prop
  ,  consequent  ::  Prop
  }
  
data LawVariant = Enforced | Monitored
\end{code}

\begin{code}
instance SerializeMany Law where
  serMany l = do
    let e = bindingsToEnv l.context
    [ser l.variant, ser l.context, serIn e l.antecedent, serIn e l.consequent]

instance Serialize LawVariant where
  ser = \case
    Enforced -> kw "enforced"
    Monitored -> kw "monitored"
\end{code}
