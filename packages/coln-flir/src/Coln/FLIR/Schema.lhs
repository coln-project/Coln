\ignore{
\begin{code}
module Coln.FLIR.Schema where

import Coln.FLIR.Law
import Coln.FLIR.Rule
import Coln.FLIR.Table
import SExp.Tree
\end{code}
}

Each realm\footnote{We will soon change the terminology ``realm'' to ``root theory.''} in a Coln source file produces a schema in FLIR.

\begin{code}
data Schema = Schema
  {  tables  ::  [(Symbol, Table)]
  ,  rules   ::  [(Symbol, Rule)]
  ,  laws    ::  [(Symbol, Law)]
  }
\end{code}

\noindent A schema serializes fairly directly.

\begin{code}
instance Serialize Schema where
  ser schema = ser []
\end{code}
