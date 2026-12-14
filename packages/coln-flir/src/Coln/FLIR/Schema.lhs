\ignore{
\begin{code}
module Coln.FLIR.Schema where

import Coln.FLIR.Law
import Coln.FLIR.Rule
import Coln.FLIR.Table
import SExp.Datum
import SExp.Deserialize
\end{code}
}

Each realm\footnote{We will soon change the terminology ``realm'' to ``root theory.''} in a Coln source file produces a schema in FLIR. A \defcase{schema} is just a list of \emph{declarations}. A \defcase{declaration} associates a name with either a table (\S\ref{sec:tables}), rule (\S\ref{sec:rules}), or law (\S\ref{sec:laws}).

\begin{code}
data DeclarationBody
  =  DeclareTable Table
  |  DeclareRule Rule
  |  DeclareLaw Law
  deriving (Eq, Show)

newtype Schema = Schema { declarations :: [(Symbol, DeclarationBody)] }
  deriving (Eq, Show)
\end{code}

\noindent The natural serialization for a schema, following the structure of the data type, would be something like @(<x> (table <body>)) (<y> (rule <body>)) ...@. For readability, we instead serialize as @(table <x> <body>...) (rule <y> <body>...)@. 

\begin{code}
serDecl :: (Symbol, DeclarationBody) -> Datum ()
serDecl (x, body) = case body of
  DeclareTable t  ->  compound_ ([kw "table", ser x] ++ serMany t)
  DeclareRule r   ->  compound_ ([kw "rule", ser x] ++ serMany r)
  DeclareLaw l    ->  compound_ ([kw "law", ser x] ++ serMany l)

instance SerializeMany Schema where
  serMany schema = map serDecl schema.declarations
\end{code}

\noindent An example schema may be seen in Figure~\ref{fig:graph-schema}.

\begin{figure}
  \begin{verbatim}
(table 'vertex (ground) ())
(law 'vertex/foreignKey ((%v 'vertex)) (and ('vertex (id v))) (and))
(table 'edge (ground) ((%a 'vertex) (%b 'vertex)))
(law 'edge/foreignKey ((%a 'vertex) (%b 'vertex) (%c 'edge))
  (and ('edge (id %c) %a %b))
  (and ('vertex (id %a)) ('vertex (id %b))))
  \end{verbatim}
  \caption{The schema for graphs}
  \label{fig:graph-schema}
\end{figure}

\ignore{
\begin{code}
deserDecl :: forall l. Datum l -> Deser l (Symbol, DeclarationBody)
deserDecl d =
  headedCases
    d
    [ ("table", decl DeclareTable)
    , ("rule", decl DeclareRule)
    , ("law", decl DeclareLaw)
    ]
 where
  decl :: DeserializeMany a => (a -> DeclarationBody) -> Data l -> Deser l (Symbol, DeclarationBody)
  decl f = \case
    [] -> wrongLength (Just (loc d)) "or more elements in a declaration" 2 []
    x : body -> (,) <$> deser x <*> (f <$> deserMany body)

instance DeserializeMany Schema where
  deserMany ds = Schema <$> collect (deserDecl <$> ds)
\end{code}
}
