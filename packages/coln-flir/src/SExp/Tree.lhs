\ignore{
\begin{code}
module SExp.Tree where

import Data.ByteString (ByteString)
import Data.Text (Text)
import Data.Vector qualified as V
\end{code}
}

Classically, an s-expression is either an \emph{atom} or a \emph{group}, which is a list of s-expressions enclosed in parentheses and separated by whitespace. We include a type parameter |l| so that when parsing, we can store source locations, but when creating s-expressions from code, we do not have to have source locations (in that case, we use |SExp ()|).

\begin{code}
data SExp l
  =  Atom Atom l
  |  Group [SExp l] l
\end{code}

There is some freedom in choosing the kinds of atom one allows. In FLIR, we take the following definition of atom.

\begin{code}
newtype Symbol = Symbol { content :: Text }

data Atom
  =  AInt Int
  |  AString Text
  |  AVar Text
  |  ASymbol Symbol
  |  AKeyword Text
  |  AHash ByteString
\end{code}

We implement the conversion from the algebraic data structures that make up FLIR to s-expressions using the typeclasses |Serialize| and |SerializeMany|.

\begin{code}
class Serialize a where
  ser :: a -> SExp ()

class SerializeMany a where
  serMany :: a -> [SExp ()]
\end{code}

\noindent |Serialize| is implemented for some basic classes as follows.

\begin{code}
instance Serialize (SExp ()) where
  ser = id

instance Serialize a => Serialize [a] where
  ser xs = Group (fmap ser xs) ()

instance (Serialize a, Serialize b) => Serialize (a, b) where
  ser (x, y) = ser [ser x, ser y]
  
instance (Serialize a, Serialize b, Serialize c) => Serialize (a, b, c) where
  ser (x, y, z) = ser [ser x, ser y, ser z]

instance Serialize Atom where
  ser a = Atom a ()

instance Serialize Int where
  ser i = ser $ AInt i

instance Serialize Symbol where
  ser s = ser $ ASymbol s

instance Serialize ByteString where
  ser s = ser $ AHash s

kw :: Text -> SExp ()
kw t = ser $ AKeyword t
\end{code}

\noindent This allows us to produce \((\kw{plus}\,1\,2)\) with |ser (kw "plus", 1, 2)|.

In FLIR data structures, variables are often identified by integers, which count from the start of the context. We include a special class to serialize these with variable names substituted in for numerical index.

\begin{code}
newtype Env = Env { names :: V.Vector Text }

newtype Id = Id { index :: Int }

class SerializeInEnv a where
  serIn :: Env -> a -> SExp ()

instance SerializeInEnv Id where
  serIn e i = ser $ AVar $ e.names V.! i.index
\end{code}
